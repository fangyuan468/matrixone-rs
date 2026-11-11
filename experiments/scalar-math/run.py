#!/usr/bin/env python3
"""Compare finite f64 inputs; this is a math probe, not an SQL regression."""
import argparse
from collections import Counter, defaultdict
import hashlib
import json
import os
from pathlib import Path
import random
import re
import struct
import subprocess

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent


def run(command, *, env=None, data=None):
    return subprocess.run(command, input=data, text=True, env=env, check=True,
                          stdout=subprocess.PIPE).stdout


def bits(value):
    return struct.pack(">d", float(value)).hex()


def value(text):
    return "NULL" if text.lower() == "null" else bits(text)


def normalized(sql):
    return "".join(sql.lower().split())


def official_sample(source, filename, sql, op, column=0):
    case = source / "test/distributed/cases/function" / filename
    result = case.with_suffix(".result")
    assert any(normalized(line) == normalized(sql) for line in case.read_text().splitlines()), sql
    lines = result.read_text().splitlines()
    indices = [i for i, line in enumerate(lines) if normalized(line) == normalized(sql)]
    assert len(indices) == 1, (sql, indices)
    raw = re.split(r"\s+", lines[indices[0] + 2].strip())[column]
    return {"case": str(case.relative_to(source)), "result_line": indices[0] + 3,
            "sql": sql, "column": column + 1, "input": op,
            "expected": raw, "expected_bits": value(raw),
            "case_sha256": hashlib.sha256(case.read_bytes()).hexdigest(),
            "result_sha256": hashlib.sha256(result.read_bytes()).hexdigest()}


def corpus():
    unary = ["NULL", "-750", "-1", "-0.0", "0", "5e-324", "1e-300", "1e-17",
             "0.1", "0.5", "1", "2", "3", "9", "10", "100", "1000", "1024",
             "0.141241241241313", "1e100", "1.7976931348623157e308", "709", "710"]
    cases = [(op, x) for op in ("ln", "log2", "log10", "exp") for x in unary]
    cases += [("pi",), ("log", "3", "9"), ("log", "10", "100"),
              ("log", "1", "1"), ("log", "-1", "2"), ("log", "2", "-1"),
              ("log", "NULL", "2"), ("log", "2", "NULL"),
              ("pow", "10", "100"), ("pow", "2", "100"), ("pow", "4", "0.5"),
              ("pow", "-2", "-3"), ("pow", "-2", "0.5"), ("pow", "0", "-1"),
              ("pow", "1e308", "2"), ("pow", "NULL", "0")]
    rng = random.Random(20261112)
    for _ in range(512):
        x = 10.0 ** rng.uniform(-300, 300)
        a = format(x, ".17g")
        for op in ("ln", "log2", "log10"):
            cases.append((op, a))
        cases.append(("exp", format(rng.uniform(-750, 715), ".17g")))
        cases.append(("log", format(10.0 ** rng.uniform(-10, 10), ".17g"), a))
        cases.append(("pow", format(rng.uniform(-8, 8), ".17g"),
                      format(rng.uniform(-10, 10), ".17g")))
    return cases


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--libm-source", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    source = args.mo_source.resolve()
    revision = run(["git", "-C", str(ROOT), "rev-parse", "HEAD"]).strip()
    mo_revision = subprocess.check_output(["git", "-C", str(source), "rev-parse", "HEAD"], text=True).strip()
    if mo_revision != "f964de9bf3494da9afed7e001f0b44ba23b6f8eb":
        raise SystemExit("unexpected MO revision")
    libm_source = args.libm_source.resolve()
    if not args.output.resolve().is_relative_to(ROOT):
        raise SystemExit("output must be inside this worktree")
    metadata = (libm_source / "Cargo.toml").read_text()
    if 'name = "libm"' not in metadata or 'version = "0.2.16"' not in metadata:
        raise SystemExit("libm 0.2.16 source required")
    build = ROOT / "target/scalar-math"
    build.mkdir(parents=True, exist_ok=True)
    for name in ("tmp", "go-cache", "go-mod", "go-path", "cargo-home"):
        (build / name).mkdir(exist_ok=True)
    env = dict(os.environ, TMPDIR=str(build / "tmp"), GOTMPDIR=str(build / "tmp"),
               GOCACHE=str(build / "go-cache"), GOMODCACHE=str(build / "go-mod"),
               GOPATH=str(build / "go-path"), GOTELEMETRY="off", GOTOOLCHAIN="local",
               GOPROXY="off", GOSUMDB="off", CARGO_HOME=str(build / "cargo-home"),
               CARGO_TARGET_DIR=str(build / "cargo-target"))
    # A private scratch workspace uses libm's normal build script and default
    # features; the real repository's manifest and lockfile remain unchanged.
    scratch = build / "cargo-probe"
    scratch.mkdir(exist_ok=True)
    manifest = ("[workspace]\n[package]\nname = \"scalar-math-probe\"\nversion = \"0.1.0\"\n"
                "edition = \"2024\"\n[dependencies]\nlibm = { path = "
                + json.dumps(str(libm_source)) + " }\n[[bin]]\nname = \"probe\"\npath = "
                + json.dumps(str(HERE / "probe.rs")) + "\n")
    (scratch / "Cargo.toml").write_text(manifest)
    run(["cargo", "build", "--offline", "--release", "-j", "1", "--manifest-path",
         str(scratch / "Cargo.toml")], env=env)
    run(["go", "build", "-p", "1", "-o", str(build / "oracle"), str(HERE / "oracle.go")], env=env)
    cases = corpus()
    payload = "".join("\t".join(case) + "\n" for case in cases)
    outputs = {name: run(cmd, env=env, data=payload).splitlines() for name, cmd in
               (("go", [str(build / "oracle")]),
                ("rust_std", [str(build / "cargo-target/release/probe"), "std"]),
                ("rust_libm", [str(build / "cargo-target/release/probe"), "libm"]))}
    assert all(len(rows) == len(cases) for rows in outputs.values())
    # Check semantic boundaries independently of cross-implementation equality.
    boundaries = {("ln", "0"): "NULL", ("ln", "NULL"): "NULL",
                  ("log10", "-1"): "NULL", ("log2", "-0.0"): "NULL",
                  ("log", "1", "1"): "NULL", ("log", "2", "NULL"): "NULL",
                  ("exp", "710"): "OVERFLOW", ("pow", "NULL", "0"): "NULL",
                  ("pow", "-2", "0.5"): "NAN", ("pow", "0", "-1"): "+INF"}
    for case, expected in boundaries.items():
        index = cases.index(case)
        for name, rows in outputs.items():
            assert rows[index] == expected, (case, name, rows[index], expected)
    counts = {name: Counter() for name in ("rust_std", "rust_libm")}
    examples = {name: defaultdict(list) for name in counts}
    for i, case in enumerate(cases):
        for name in counts:
            equal = outputs[name][i] == outputs["go"][i]
            counts[name][f"{case[0]}_{'equal' if equal else 'different'}"] += 1
            if not equal and len(examples[name][case[0]]) < 4:
                examples[name][case[0]].append({"input": case, "go": outputs["go"][i],
                                                name: outputs[name][i]})
    specs = [
        ("func_math_ln.test", "SELECT ln(2);", ("ln", "2")),
        ("func_math_log.test", "SELECT LOG(2);", ("ln", "2")),
        ("func_math_log.test", "SELECT LOG(10,100);", ("log", "10", "100")),
        ("func_math_log10.test", "SELECT log10(1000);", ("log10", "1000")),
        ("func_math_log2.test", "SELECT log2(1024);", ("log2", "1024")),
        ("func_math_exp.test", "SELECT EXP(2);", ("exp", "2")),
        ("func_math_power.test", "SELECT power(10,100);", ("pow", "10", "100")),
        ("func_math_power.test", "SELECT power(2,100);", ("pow", "2", "100")),
    ]
    samples = []
    for filename, sql, op in specs:
        sample = official_sample(source, filename, sql, op)
        index = cases.index(op)
        sample["candidate_bits"] = {name: result[index] for name, result in outputs.items()}
        sample["matches_numeric_bits"] = {name: result[index] == sample["expected_bits"]
                                          for name, result in outputs.items()}
        samples.append(sample)
    sample = official_sample(source, "func_math_log.test",
                             "select log(exp(10)),log(-1),log(NULL),log(1,1),log(3,9),log(-1,2),log(NULL,2);",
                             ("log", "3", "9"), column=4)
    index = cases.index(("log", "3", "9"))
    sample["candidate_bits"] = {name: result[index] for name, result in outputs.items()}
    sample["matches_numeric_bits"] = {name: result[index] == sample["expected_bits"]
                                      for name, result in outputs.items()}
    samples.append(sample)
    source_digest = hashlib.sha256()
    for path in sorted((libm_source / "src").rglob("*.rs")) + [libm_source / "Cargo.toml", libm_source / "build.rs"]:
        source_digest.update(str(path.relative_to(libm_source)).encode() + b"\0" + path.read_bytes())
    report = {"description": "Isolated binary64 probe; not SQL execution or an official pass count",
              "repository_head_before_probe": revision, "mo_source_head": mo_revision,
              "rust_version": run(["rustc", "-Vv"], env=env).strip(),
              "go_version": run(["go", "version"], env=env).strip(),
              "libm_version": "0.2.16", "libm_license": "MIT",
              "libm_source_sha256": source_digest.hexdigest(), "libm_default_features": True,
              "probe_source_sha256": {path.name: hashlib.sha256(path.read_bytes()).hexdigest()
                                       for path in (HERE / "run.py", HERE / "oracle.go", HERE / "probe.rs")},
              "random_seed": 20261112,
              "corpus_count": len(cases), "corpus_sha256": hashlib.sha256(payload.encode()).hexdigest(),
              "boundary_checks": {"vectors": len(boundaries), "implementations": len(outputs), "passed": True},
              "counts_by_function": {k: dict(sorted(v.items())) for k, v in counts.items()},
              "difference_examples": examples, "official_result_samples": samples,
              "limits": ["no SQL parser, binder, server, wire metadata or implicit casts",
                         "Go reference mirrors pinned MO math wrappers but is not the MO server",
                         "NaN/Inf are classifications; SQL transport behavior is unverified",
                         "bit comparisons of selected result values are not official tester results"]}
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps({"corpus_count": len(cases), "counts_by_function": report["counts_by_function"],
                      "official_result_samples": samples, "output": str(args.output)}, indent=2))


if __name__ == "__main__":
    main()
