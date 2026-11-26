#!/usr/bin/env python3
"""Physical source line inventory and checks for the existing language boundaries."""
import argparse
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
SUFFIXES = {".go", ".rs", ".py", ".h", ".cc", ".java"}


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", type=Path, help="write Markdown inventory")
    args = parser.parse_args()
    paths = subprocess.check_output(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"],
        cwd=ROOT,
    ).decode().split("\0")
    sources = {
        name: (ROOT / name).read_text()
        for name in sorted(set(paths))
        if Path(name).suffix in SUFFIXES and (ROOT / name).is_file()
    }
    failures = []
    graph = {}
    for name, source in sources.items():
        if name.endswith(".go") and re.search(r'^import "C"', source, re.M):
            if Path(name).parent.as_posix() != "internal/kernel":
                failures.append(f"{name}: cgo belongs to internal/kernel")
        if name.endswith(".rs") and "#[unsafe(no_mangle)]" in source:
            if not name.startswith("crates/bridge/src/"):
                failures.append(f"{name}: C exports belong to crates/bridge")
        if Path(name).parent.as_posix() == "crates/kernel/src":
            graph[Path(name).stem] = set(re.findall(r"crate::([a-z_]+)::", source))
            if re.search(r'extern "C"|mors_bridge::', source):
                failures.append(f"{name}: kernel must not depend on the ABI")

    # Direct module references in this codebase; compiler/vet still check real types/imports.
    failures.extend(dependency_cycles(graph))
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
                  "边界检查通过：cgo 仅在 internal/kernel；C 导出仅在 bridge；Rust 内核无直接模块依赖环。", ""])
    report = "\n".join(lines)
    if args.write:
        (ROOT / args.write).write_text(report)
        print(f"Wrote {args.write}: {len(sources)} files; language boundaries checked")
    else:
        print(report, end="")
    return 0


if __name__ == "__main__":
    sys.exit(main())
