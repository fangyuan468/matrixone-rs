#!/usr/bin/env python3
"""Physical source line inventory and checks for language and production-code boundaries."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
SUFFIXES = {".go", ".rs", ".py", ".h", ".cc", ".java"}

BENCHMARK_IDENT_TERMS = (
    "tpch",
    "lineitem",
    "partsupp",
    "l_shipdate",
    "l_orderkey",
    "l_suppkey",
    "l_partkey",
    "l_returnflag",
    "l_linestatus",
    "l_extendedprice",
    "l_discount",
    "l_quantity",
    "o_orderkey",
    "o_custkey",
    "o_orderdate",
    "o_orderstatus",
    "c_custkey",
    "c_mktsegment",
    "s_suppkey",
    "s_nationkey",
    "n_nationkey",
    "r_regionkey",
    "ps_partkey",
    "ps_suppkey",
    "p_partkey",
    "l_tax", "l_commitdate", "l_receiptdate", "l_shipinstruct", "l_shipmode", "l_comment",
    "o_orderpriority", "o_clerk", "o_shippriority", "o_totalprice", "o_comment",
    "c_name", "c_address", "c_nationkey", "c_phone", "c_acctbal", "c_comment",
    "s_name", "s_address", "s_phone", "s_acctbal", "s_comment",
    "n_name", "n_regionkey", "n_comment", "r_name", "r_comment",
    "ps_availqty", "ps_supplycost", "ps_comment", "p_name", "p_mfgr", "p_brand",
    "p_type", "p_size", "p_container", "p_retailprice", "p_comment",
)
BENCHMARK_TABLES = {"orders", "customer", "supplier", "nation", "region", "part"}
TABLE_NAME_VARS = {"table", "table_name", "relation", "relation_name"}

BENCHMARK_IDENT_RE = re.compile(
    r"(?<![a-z0-9])(?:" + "|".join(BENCHMARK_IDENT_TERMS) + r"|q(?:[1-9]|1[0-9]|2[0-2]))(?![a-z0-9])",
    re.IGNORECASE,
)
BENCHMARK_STRING_RE = re.compile(
    r"(?<![a-z0-9])(?:" + "|".join(BENCHMARK_IDENT_TERMS) + r"|q(?:[1-9]|1[0-9]|2[0-2]))(?![a-z0-9])",
    re.IGNORECASE,
)


def is_kernel_production_rs(name: str) -> bool:
    """Return True for non-test Rust production sources under crates/kernel/src/."""
    path = Path(name)
    if path.suffix != ".rs":
        return False
    posix = path.as_posix()
    if not posix.startswith("crates/kernel/src/"):
        return False
    if posix.startswith("crates/kernel/src/bin/"):
        return False
    if path.name.endswith("_tests.rs") or path.name == "tests.rs":
        return False
    return True


def is_boundary_production_rs(name: str) -> bool:
    """Non-test Rust sources under crates/kernel/src and crates/bridge/src."""
    path = Path(name)
    if path.suffix != ".rs":
        return False
    posix = path.as_posix()
    if not (posix.startswith("crates/kernel/src/") or posix.startswith("crates/bridge/src/")):
        return False
    if path.name.endswith("_tests.rs") or path.name == "tests.rs" or "tests" in path.parts:
        return False
    return True


def _lex_rust(source: str):
    """Tokenize Rust source into (kind, text, line) while stripping comments."""
    tokens = []
    n = len(source)
    i = 0
    line = 1

    while i < n:
        ch = source[i]
        if ch == "\n":
            line += 1
            i += 1
            continue
        if ch in " \t\r\f\v":
            i += 1
            continue
        # Line comment.
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            i += 2
            while i < n and source[i] != "\n":
                i += 1
            continue
        # Nested block comment.
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            i += 2
            depth = 1
            while i < n and depth > 0:
                if source[i] == "\n":
                    line += 1
                    i += 1
                elif source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue
        # Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#.
        raw_start = None
        if ch == "r":
            raw_start = i + 1
        elif ch in ("b", "c") and i + 1 < n and source[i + 1] == "r":
            raw_start = i + 2
        if raw_start is not None:
            j = raw_start
            while j < n and source[j] == "#":
                j += 1
            if j < n and source[j] == '"':
                hashes = j - raw_start
                start_line = line
                j += 1
                content_start = j
                closing = '"' + ("#" * hashes)
                end_idx = source.find(closing, j)
                if end_idx == -1:
                    content = source[content_start:]
                    line += content.count("\n")
                    tokens.append(("STR", content, start_line))
                    break
                content = source[content_start:end_idx]
                line += content.count("\n")
                tokens.append(("STR", content, start_line))
                i = end_idx + len(closing)
                continue
        # Byte / C string literal: b"...", c"...".
        if ch in ("b", "c") and i + 1 < n and source[i + 1] == '"':
            i += 1
            ch = '"'
        # Normal string literal.
        if ch == '"':
            start_line = line
            i += 1
            buf = []
            while i < n:
                c = source[i]
                if c == "\\" and i + 1 < n:
                    nxt = source[i + 1]
                    if nxt == "\n":
                        line += 1
                    buf.append(c)
                    buf.append(nxt)
                    i += 2
                    continue
                if c == '"':
                    i += 1
                    break
                if c == "\n":
                    line += 1
                buf.append(c)
                i += 1
            content = "".join(buf)
            content = re.sub(r"\\x([0-7][0-9a-fA-F])|\\u\{([0-9a-fA-F_]+)\}",
                             lambda m: chr(int((m[1] or m[2]).replace("_", ""), 16)), content)
            content = re.sub(r"\\\n\s*", "", content)
            tokens.append(("STR", content, start_line))
            continue
        # Byte char literal b'...'.
        if ch == "b" and i + 1 < n and source[i + 1] == "'":
            i += 2
            while i < n:
                c = source[i]
                if c == "\\" and i + 1 < n:
                    if source[i + 1] == "\n":
                        line += 1
                    i += 2
                    continue
                if c == "'":
                    i += 1
                    break
                if c == "\n":
                    line += 1
                i += 1
            continue
        # Char literal '...' vs lifetime 'a.
        if ch == "'":
            if i + 1 < n and source[i + 1] == "\\":
                i += 2
                while i < n:
                    c = source[i]
                    if c == "\\" and i + 1 < n:
                        i += 2
                        continue
                    if c == "'":
                        i += 1
                        break
                    if c == "\n":
                        line += 1
                    i += 1
                continue
            if i + 2 < n and source[i + 1] not in ("\n", "\r", "'") and source[i + 2] == "'":
                i += 3
                continue
            # Lifetime token: consume the leading apostrophe and let the name be skipped.
            i += 1
            while i < n and (source[i].isalnum() or source[i] == "_"):
                i += 1
            continue
        # Raw identifier r#ident.
        if (
            ch == "r"
            and i + 2 < n
            and source[i + 1] == "#"
            and (source[i + 2].isalpha() or source[i + 2] == "_")
        ):
            start_line = line
            j = i + 2
            while j < n and (source[j].isalnum() or source[j] == "_"):
                j += 1
            tokens.append(("IDENT", source[i + 2 : j], start_line))
            i = j
            continue
        # Identifier.
        if ch.isalpha() or ch == "_":
            start_line = line
            j = i + 1
            while j < n and (source[j].isalnum() or source[j] == "_"):
                j += 1
            tokens.append(("IDENT", source[i:j], start_line))
            i = j
            continue
        # Number literal (skip digits/suffix so e.g. 0x... isn't split into idents).
        if ch.isdigit():
            j = i + 1
            while j < n and (source[j].isalnum() or source[j] == "_"):
                j += 1
            i = j
            continue
        tokens.append(("PUNCT", ch, line))
        i += 1
    return tokens


def _match_delimited(tokens, start: int, open_ch: str, close_ch: str) -> int:
    """Given tokens[start] == ('PUNCT', open_ch, _), return index after matching close_ch."""
    depth = 0
    i = start
    n = len(tokens)
    while i < n:
        kind, text, _ = tokens[i]
        if kind == "PUNCT":
            if text == open_ch:
                depth += 1
            elif text == close_ch:
                depth -= 1
                if depth == 0:
                    return i + 1
        i += 1
    return n


def _is_cfg_test_args(args) -> bool:
    """Return True for cfg(test) or cfg(all(..., test, ...)), never cfg(not(test))."""
    if len(args) == 1 and args[0][0] == "IDENT" and args[0][1] == "test":
        return True
    if (
        len(args) >= 4
        and args[0][0] == "IDENT"
        and args[0][1] == "all"
        and args[1][0] == "PUNCT"
        and args[1][1] == "("
        and args[-1][0] == "PUNCT"
        and args[-1][1] == ")"
    ):
        inner = args[2:-1]
        depth = 0
        part = []
        for tok in inner:
            if tok[0] == "PUNCT" and tok[1] == "(":
                depth += 1
                part.append(tok)
            elif tok[0] == "PUNCT" and tok[1] == ")":
                depth -= 1
                part.append(tok)
            elif tok[0] == "PUNCT" and tok[1] == "," and depth == 0:
                if _is_cfg_test_args(part):
                    return True
                part = []
            else:
                part.append(tok)
        if _is_cfg_test_args(part):
            return True
    return False


def _parse_cfg_attribute(tokens, start: int):
    """If tokens[start:] starts an attribute #[...] or #![...], return (is_inner, is_cfg_test, next_idx)."""
    n = len(tokens)
    if start >= n or tokens[start][0] != "PUNCT" or tokens[start][1] != "#":
        return None
    j = start + 1
    is_inner = False
    if j < n and tokens[j][0] == "PUNCT" and tokens[j][1] == "!":
        is_inner = True
        j += 1
    if j >= n or tokens[j][0] != "PUNCT" or tokens[j][1] != "[":
        return None
    end = _match_delimited(tokens, j, "[", "]")
    inner = tokens[j + 1 : end - 1]
    is_cfg_test = (
        len(inner) >= 4
        and inner[0][0] == "IDENT"
        and inner[0][1] == "cfg"
        and inner[1][0] == "PUNCT"
        and inner[1][1] == "("
        and inner[-1][0] == "PUNCT"
        and inner[-1][1] == ")"
        and _is_cfg_test_args(inner[2:-1])
    )
    return (is_inner, is_cfg_test, end)


def _crate_level_cfg_test(tokens) -> bool:
    """Return True when a crate-level #![cfg(test)] makes the file test-only."""
    depth = 0
    for index, token in enumerate(tokens):
        if depth == 0 and token[:2] == ("PUNCT", "#"):
            attr = _parse_cfg_attribute(tokens, index)
            if attr is not None and attr[0] and attr[1]:
                return True
        if token[:2] == ("PUNCT", "{"):
            depth += 1
        elif token[:2] == ("PUNCT", "}"):
            depth = max(0, depth - 1)
    return False


def _forbidden_lints_in_allow_args(args):
    """Return top-level dead_code or unused lint names. Skip path-qualified names."""
    found = []
    depth = 0
    for index, (kind, text, _line) in enumerate(args):
        if kind == "PUNCT" and text in "([{":
            depth += 1
            continue
        if kind == "PUNCT" and text in ")]}":
            depth = max(0, depth - 1)
            continue
        if depth != 0 or kind != "IDENT" or text not in ("dead_code", "unused"):
            continue
        prev = args[index - 1][:2] if index else None
        nxt = args[index + 1][:2] if index + 1 < len(args) else None
        if prev == ("PUNCT", ":") or nxt == ("PUNCT", ":"):
            continue
        if text not in found:
            found.append(text)
    return found


def _module_blanket_allow_hits(tokens):
    """Return (line, lints) for inner allow(dead_code) or allow(unused)."""
    hits = []
    index = 0
    limit = len(tokens)
    while index < limit:
        if tokens[index][:2] != ("PUNCT", "#") or index + 2 >= limit:
            index += 1
            continue
        if tokens[index + 1][:2] != ("PUNCT", "!") or tokens[index + 2][:2] != ("PUNCT", "["):
            index += 1
            continue
        end = _match_delimited(tokens, index + 2, "[", "]")
        body = tokens[index + 3:end - 1]
        cursor = 0
        while cursor < len(body):
            if body[cursor][:2] == ("IDENT", "allow") and cursor + 1 < len(body) and body[cursor + 1][:2] == ("PUNCT", "("):
                allow_end = _match_delimited(body, cursor + 1, "(", ")")
                lints = _forbidden_lints_in_allow_args(body[cursor + 2:allow_end - 1])
                if lints:
                    hits.append((body[cursor][2], lints))
                cursor = allow_end
                continue
            cursor += 1
        index = end if end > index else index + 1
    return hits


def check_production_module_allows(sources):
    """Forbid module-level dead_code and unused allows in production Rust."""
    failures = []
    for name in sorted(sources):
        if not is_boundary_production_rs(name):
            continue
        tokens = _lex_rust(sources[name])
        if _crate_level_cfg_test(tokens):
            continue
        for line, lints in _module_blanket_allow_hits(tokens):
            failures.append(
                f"{name}:{line}: forbidden module-level allow({', '.join(lints)}) in production Rust; "
                "delete the unused item or gate test-only helpers with #[cfg(test)]"
            )
    return failures


def _skip_rust_item_or_stmt(tokens, start: int) -> int:
    """Skip one Rust item or statement following a #[cfg(test)] outer attribute."""
    n = len(tokens)
    i = start
    # Skip any stacked outer attributes #[...].
    while i < n:
        attr = _parse_cfg_attribute(tokens, i)
        if attr is not None and not attr[0]:
            i = attr[2]
            continue
        break
    if i >= n:
        return n

    # `let ...;` statement: advance until semicolon at delimiter depth 0.
    if tokens[i][0] == "IDENT" and tokens[i][1] == "let":
        paren = bracket = brace = 0
        while i < n:
            kind, text, _ = tokens[i]
            if kind == "PUNCT":
                if text == "(":
                    paren += 1
                elif text == ")":
                    paren = max(0, paren - 1)
                elif text == "[":
                    bracket += 1
                elif text == "]":
                    bracket = max(0, bracket - 1)
                elif text == "{":
                    brace += 1
                elif text == "}":
                    brace = max(0, brace - 1)
                elif text == ";" and paren == 0 and bracket == 0 and brace == 0:
                    return i + 1
            i += 1
        return n

    # `if ... { ... } [else if ... { ... } | else { ... }]`
    if tokens[i][0] == "IDENT" and tokens[i][1] == "if":
        while i < n:
            paren = bracket = 0
            while i < n:
                kind, text, _ = tokens[i]
                if kind == "PUNCT":
                    if text == "(":
                        paren += 1
                    elif text == ")":
                        paren = max(0, paren - 1)
                    elif text == "[":
                        bracket += 1
                    elif text == "]":
                        bracket = max(0, bracket - 1)
                    elif text == "{" and paren == 0 and bracket == 0:
                        i = _match_delimited(tokens, i, "{", "}")
                        break
                    elif text == ";" and paren == 0 and bracket == 0:
                        return i + 1
                i += 1
            if i < n and tokens[i][0] == "IDENT" and tokens[i][1] == "else":
                i += 1
                if i < n and tokens[i][0] == "IDENT" and tokens[i][1] == "if":
                    i += 1
                    continue
                if i < n and tokens[i][0] == "PUNCT" and tokens[i][1] == "{":
                    i = _match_delimited(tokens, i, "{", "}")
                break
            break
        if i < n and tokens[i][0] == "PUNCT" and tokens[i][1] == ";":
            i += 1
        return i

    # A field or enum variant ends at a comma or its enclosing delimiter,
    # not at the end of the next method. Keep commas inside generic types.
    angles = 0
    closing = {"(": ")", "[": "]", "{": "}"}
    while i < n:
        kind, text, _ = tokens[i]
        if kind == "PUNCT":
            if text in closing:
                i = _match_delimited(tokens, i, text, closing[text])
                if text == "{":
                    if i < n and tokens[i][:2] == ("PUNCT", ";"):
                        i += 1
                    return i
                continue
            if text in (")", "}", "]"):
                return i
            if text == ";" or (text == "," and angles == 0):
                return i + 1
            if text == "<":
                angles += 1
            elif text == ">" and tokens[i - 1][:2] != ("PUNCT", "-"):
                angles = max(0, angles - 1)
        i += 1
    return n


def _strip_cfg_test_tokens(tokens):
    """Remove tokens guarded by #[cfg(test)] or #![cfg(test)]."""
    kept = []
    i = 0
    n = len(tokens)
    brace_depth = 0
    while i < n:
        attr = _parse_cfg_attribute(tokens, i)
        if attr is not None:
            is_inner, is_cfg_test, end = attr
            if is_cfg_test:
                if is_inner:
                    if brace_depth == 0:
                        return []
                    # An inner attribute applies only to its enclosing block.
                    # Stop before its closing brace so surrounding code remains visible.
                    depth = 0
                    i = end
                    while i < n:
                        if tokens[i][:2] == ("PUNCT", "{"):
                            depth += 1
                        elif tokens[i][:2] == ("PUNCT", "}"):
                            if depth == 0:
                                break
                            depth -= 1
                        i += 1
                    continue
                i = _skip_rust_item_or_stmt(tokens, end)
                continue
        kept.append(tokens[i])
        if tokens[i][:2] == ("PUNCT", "{"):
            brace_depth += 1
        elif tokens[i][:2] == ("PUNCT", "}"):
            brace_depth -= 1
        i += 1
    return kept


def check_benchmark_special_cases(name: str, source: str):
    """Reject benchmark-specific table/column/query special cases in production kernel code."""
    if not is_kernel_production_rs(name):
        return []
    tokens = _strip_cfg_test_tokens(_lex_rust(source))
    failures = []
    execution_scope = (name in {"crates/kernel/src/query.rs", "crates/kernel/src/join.rs",
                                "crates/kernel/src/aggregate.rs"}
                       or name.startswith(("crates/kernel/src/execute/",
                                           "crates/kernel/src/join/",
                                           "crates/kernel/src/aggregate/"))
                       or name in {"crates/kernel/src/engine/subquery.rs",
                                   "crates/kernel/src/engine/derived_query.rs"})
    table_match_arms = set()
    if execution_scope:
        for index, token in enumerate(tokens):
            if (token[:2] == ("PUNCT", "{") and index >= 2
                    and tokens[index - 2][:2] == ("IDENT", "match")
                    and tokens[index - 1][1] in TABLE_NAME_VARS):
                end = _match_delimited(tokens, index, "{", "}")
                table_match_arms.update(range(index + 1, end - 1))
    for index, (kind, text, line_no) in enumerate(tokens):
        if kind == "IDENT":
            match = BENCHMARK_IDENT_RE.search(text)
            if match:
                failures.append(
                    f"{name}:{line_no}: forbidden benchmark-specific identifier '{text}' "
                    f"(matched '{match.group(0)}') in kernel production code; "
                    "remove benchmark special-casing and implement a general mechanism"
                )
        elif kind == "STR":
            match = BENCHMARK_STRING_RE.search(text)
            if match:
                failures.append(
                    f"{name}:{line_no}: forbidden benchmark-specific string literal matching "
                    f"'{match.group(0)}' in kernel production code; "
                    "remove benchmark special-casing and implement a general mechanism"
                )
            # Common benchmark table names are also normal words: only flag
            # direct comparisons and match patterns, not arbitrary SQL data.
            before = [t[1] for t in tokens[max(0, index - 4):index]]
            after = [t[1] for t in tokens[index + 1:index + 5]]
            comparison = (before[-2:] in (["=", "="], ["!", "="])
                          or after[:2] in (["=", "="], ["!", "="])
                          or before[-3:] in ([".", "eq", "("], [".", "eq_ignore_ascii_case", "("]))
            match_arm = after[:2] == ["=", ">"]
            compared_table = ((before[-2:] in (["=", "="], ["!", "="])
                               and before[-3:-2] and before[-3] in TABLE_NAME_VARS)
                              or (after[:2] in (["=", "="], ["!", "="])
                                  and after[2:3] and after[2] in TABLE_NAME_VARS)
                              or (before[-3:] in ([".", "eq", "("], [".", "eq_ignore_ascii_case", "("])
                                  and before[-4:-3] and before[-4] in TABLE_NAME_VARS))
            table_branch = (execution_scope and text != "*"
                            and (compared_table
                                 or (match_arm and index in table_match_arms)))
            if ((text.lower() in BENCHMARK_TABLES and (comparison or match_arm))
                    or table_branch):
                failures.append(
                    f"{name}:{line_no}: hard-coded table name '{text}' in comparison or match; "
                    "remove benchmark special-casing and implement a general mechanism"
                )
    return failures


def dependency_cycles(graph):
    """Report back edges without revisiting every path through a dense DAG."""
    done = set()
    active = set()
    stack = []
    failures = []

    def visit(module):
        if module in active:
            start = stack.index(module)
            failures.append("kernel dependency cycle: " + " -> ".join([*stack[start:], module]))
            return
        if module in done:
            return
        active.add(module)
        stack.append(module)
        for dependency in sorted(graph.get(module, set())):
            visit(dependency)
        stack.pop()
        active.remove(module)
        done.add(module)

    for module in sorted(graph):
        visit(module)
    return failures


def _dependency_paths(source):
    """Yield explicit paths, expanding grouped Rust use trees before classifying roots."""
    tokens = _strip_cfg_test_tokens(_lex_rust(source))
    i = 0
    while i < len(tokens):
        kind, text, _ = tokens[i]
        if kind != "IDENT":
            i += 1
            continue
        if text == "use" and i + 1 < len(tokens) and tokens[i + 1][:2] != ("PUNCT", "<"):
            # Each group inherits the path to its left. An alias names the
            # binding in this scope, not another dependency.
            parents = []
            path = []
            i += 1
            while i < len(tokens):
                kind, text, _ = tokens[i]
                i += 1
                if kind == "IDENT":
                    if text == "as":
                        i += 1
                    else:
                        path.append(text)
                elif kind == "PUNCT" and text == "{":
                    parents.append(len(path))
                elif kind == "PUNCT" and text == "*":
                    path.append("*")
                elif kind == "PUNCT" and text in (",", "}", ";"):
                    prefix = parents[-1] if parents else 0
                    if len(path) > prefix:
                        yield tuple(path)
                    del path[prefix:]
                    if text == ";":
                        break
                    if text == "}" and parents:
                        parents.pop()
                        del path[parents[-1] if parents else 0:]
            continue
        path = [text]
        i += 1
        while (i + 2 < len(tokens)
               and tokens[i][:2] == ("PUNCT", ":")
               and tokens[i + 1][:2] == ("PUNCT", ":")
               and tokens[i + 2][0] == "IDENT"):
            path.append(tokens[i + 2][1])
            i += 3
        if len(path) > 1:
            yield tuple(path)


def _uses_kernel_abi(source):
    """Recognize explicit bridge imports and C calling conventions in production code."""
    if "mors_bridge" in source and any(
        path[0] == "mors_bridge" for path in _dependency_paths(source)
    ):
        return True
    if "extern" not in source:
        return False
    tokens = _strip_cfg_test_tokens(_lex_rust(source))
    for i, token in enumerate(tokens):
        if token[:2] != ("IDENT", "extern") or i + 1 == len(tokens):
            continue
        following = tokens[i + 1][:2]
        if following in (("STR", "C"), ("STR", "C-unwind"), ("IDENT", "fn"), ("PUNCT", "{")):
            return True
        if (following == ("IDENT", "crate") and i + 2 < len(tokens)
                and tokens[i + 2][:2] == ("IDENT", "mors_bridge")):
            return True
    return False


def build_kernel_dependency_graph(sources):
    """Build top-level module dependency graph across all kernel production files."""
    graph = {}
    for name, source in sources.items():
        if not is_kernel_production_rs(name):
            continue
        rel = Path(name).relative_to("crates/kernel/src")
        module = rel.stem if len(rel.parts) == 1 else rel.parts[0]
        deps = graph.setdefault(module, set())
        for path in _dependency_paths(source):
            if len(path) >= 2 and path[0] == "crate" and path[1] not in (module, "self"):
                deps.add(path[1])
    return graph


# Forbidden submodule upward/back edges that must remain absent.
FORBIDDEN_SUBMODULE_EDGES = (
    ("execute", "window", "compile"),
    ("execute", "compile", "route"),
    ("execute", "expression", "subquery"),
    ("execute", "physical", "compile"),
    ("execute", "physical", "route"),
    ("execute/compile", "logical", "join"),
    ("execute/compile", "logical", "select"),
    ("engine", "session_prepare", "session_vars"),
    ("engine", "password_policy", "accounts"),
    ("engine", "roles", "accounts"),
    ("engine", "account_tables", "accounts"),
    ("engine", "account_tables", "roles"),
    ("engine", "publication", "accounts"),
    ("engine", "protected_databases", "roles"),
    ("engine", "password_history", "roles"),
    ("engine", "login_control", "roles"),
    ("engine", "subquery", "select_lock"),
    ("engine", "multi_update", "select_source"),
    ("engine", "user_locks", "roles"),
    ("engine", "user_locks", "bootstrap"),
    ("engine", "password_history", "bootstrap"),
    ("engine", "login_control", "bootstrap"),
    ("engine", "password_policy", "bootstrap"),
)

# Require acyclic dependencies between sibling modules, including nested files.
ACYCLIC_SUBMODULE_DIRS = (
    "engine", "execute", "execute/compile", "execute/physical", "rocks",
    "snapshots", "sql", "storage", "storage/column_engine", "write",
)


def _path_modules(source):
    """External modules with literal #[path] attributes and optional visibility."""
    if not re.search(r"\bpath\s*=", source):
        return
    tokens = _strip_cfg_test_tokens(_lex_rust(source))
    for index, token in enumerate(tokens):
        if token[:2] != ("PUNCT", "#"):
            continue
        attr = _parse_cfg_attribute(tokens, index)
        if not attr or attr[2] != index + 6:
            continue
        if (tokens[index + 2][1] != "path" or tokens[index + 3][1] != "="
                or tokens[index + 4][0] != "STR"):
            continue
        pos = attr[2]
        while (extra := _parse_cfg_attribute(tokens, pos)) is not None:
            pos = extra[2]
        if pos < len(tokens) and tokens[pos][1] == "pub":
            pos += 1
            if pos < len(tokens) and tokens[pos][1] == "(":
                pos = _match_delimited(tokens, pos, "(", ")")
        if pos + 2 < len(tokens) and tokens[pos][1] == "mod" and tokens[pos + 2][1] == ";":
            yield tokens[index + 4][1], tokens[pos + 1][1]


class ModulePathCycle(ValueError):
    """An external module loads one of its own ancestors."""


def _module_paths(sources, directory):
    # A physical subdirectory may contain a group of #[path] modules whose
    # parent is outside it. Resolve their Rust names before counting super hops.
    root = Path("crates/kernel/src")
    top = Path(directory).parts[0]
    parents = {}
    files = {}
    for name, source in sources.items():
        if not is_kernel_production_rs(name):
            continue
        path = Path(name).relative_to(root)
        if path.with_suffix("").parts[0] != top:
            continue
        if path.is_relative_to(directory):
            files[path] = source
        for child, module in _path_modules(source):
            target = Path(os.path.normpath(path.parent / child))
            parents.setdefault(target, []).append((path, module))

    def resolve(path, ancestors=()):
        if path in ancestors:
            cycle = (*ancestors[ancestors.index(path):], path)
            raise ModulePathCycle("#[path] cycle: " + " -> ".join(map(str, cycle)))
        if path not in parents:
            parts = path.with_suffix("").parts
            yield parts[:-1] if parts[-1] == "mod" else parts
            return
        # The same source can be compiled under several module names.
        for parent, module in parents[path]:
            for prefix in resolve(parent, (*ancestors, path)):
                yield (*prefix, module)

    return [(parts, source) for path, source in files.items() for parts in resolve(path)]


def build_submodule_dependency_graph(sources, directory: str):
    """Build sibling-module dependency graph inside crates/kernel/src/<directory>."""
    files = _module_paths(sources, directory)
    root = Path(directory).parts
    for parts, _ in files:
        while parts[:len(root)] != root:
            root = root[:-1]
    absolute_root = ("crate", *root)
    submods = {}
    for parts, source in files:
        parts = parts[len(root):]
        if parts:
            submods.setdefault(parts[0], []).append((len(parts), source))
    graph = {mod: set() for mod in submods}
    for mod, files in submods.items():
        for depth, source in files:
            for path in _dependency_paths(source):
                if path[0] == "crate":
                    if path[:len(absolute_root)] != absolute_root:
                        continue
                    path = path[len(absolute_root):]
                elif path[0] == "super":
                    if path[:depth] != ("super",) * depth:
                        continue
                    path = path[depth:]
                if path and path[0] in submods and path[0] != mod:
                    graph[mod].add(path[0])
    return graph


def check_submodule_boundaries(sources):
    """Enforce acyclic sibling graphs in clean directories and forbid regressed edges."""
    failures = []
    graphs = {}
    for directory in ACYCLIC_SUBMODULE_DIRS:
        try:
            graph = build_submodule_dependency_graph(sources, directory)
        except ModulePathCycle as error:
            failures.append(f"submodule ({directory}) {error}")
            graphs[directory] = {}
            continue
        graphs[directory] = graph
        for cycle in dependency_cycles(graph):
            failures.append(f"submodule ({directory}) {cycle}")
    for directory, src, dst in FORBIDDEN_SUBMODULE_EDGES:
        graph = graphs.get(directory)
        if graph is None:
            graph = build_submodule_dependency_graph(sources, directory)
            graphs[directory] = graph
        if dst in graph.get(src, set()):
            failures.append(
                f"forbidden submodule dependency in {directory}: {src} -> {dst}"
            )
    return failures


def read_tracked_sources(root=None):
    """Read tracked and untracked source files the inventory gate checks."""
    root = ROOT if root is None else Path(root)
    paths = subprocess.check_output(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"],
        cwd=root,
    ).decode().split("\0")
    return {
        name: (root / name).read_text()
        for name in sorted(set(paths))
        if name and Path(name).suffix in SUFFIXES and (root / name).is_file()
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", type=Path, help="write Markdown inventory")
    args = parser.parse_args()
    sources = read_tracked_sources()
    failures = []
    for name, source in sources.items():
        if name.endswith(".go") and re.search(r'^import "C"', source, re.M):
            if Path(name).parent.as_posix() != "internal/kernel":
                failures.append(f"{name}: cgo belongs to internal/kernel")
        if name.endswith(".rs") and "#[unsafe(no_mangle)]" in source:
            if not name.startswith("crates/bridge/src/"):
                failures.append(f"{name}: C exports belong to crates/bridge")
        if is_kernel_production_rs(name) and _uses_kernel_abi(source):
            failures.append(f"{name}: kernel must not depend on the ABI")
        failures.extend(check_benchmark_special_cases(name, source))

    # Full top-level module graph across all kernel production sources (including subdirs).
    graph = build_kernel_dependency_graph(sources)
    failures.extend(dependency_cycles(graph))
    failures.extend(check_submodule_boundaries(sources))
    failures.extend(check_production_module_allows(sources))
    for failure in failures:
        print(failure, file=sys.stderr)
    if failures:
        return 1

    lines = ["# 代码文件行数", "", "由 `make inventory` 生成；物理行数包含注释和空行、仓库内维护的第三方源码，不含外部依赖及构建产物。", "",
             "行数只作人工检查提示，不设置统一硬上限，不作为质量目标或验收依据；拆分以职责、依赖和生命周期为准。", "",
             "| 文件 | 物理行数 |", "|---|---:|"]
    for name, source in sources.items():
        count = len(source.splitlines())
        lines.append(f"| [{name}](../{name}) | {count} |")
    lines.extend(["", f"合计 {len(sources)} 个代码文件，{sum(len(s.splitlines()) for s in sources.values())} 行。", "",
                  "边界检查通过。cgo 仅在 internal/kernel，C 导出仅在 bridge。Rust 内核顶层模块及纳入检查的子目录未发现显式依赖环。未发现列出的 benchmark 标识及表名分支。生产 Rust 无模块级 `#![allow(dead_code)]` 或 `#![allow(unused)]`。", ""])
    report = "\n".join(lines)
    if args.write:
        (ROOT / args.write).write_text(report)
        print(f"Wrote {args.write}: {len(sources)} files; language boundaries checked")
    else:
        print(report, end="")
    return 0


if __name__ == "__main__":
    sys.exit(main())
