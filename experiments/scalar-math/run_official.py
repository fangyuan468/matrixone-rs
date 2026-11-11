#!/usr/bin/env python3
"""Run six original MO files serially against a supplied *baseline* binary.

Uses the repository's unchanged official runner; only overrides its dynamic
loopback port to satisfy this experiment's dedicated port range.
"""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import mo_regression  # noqa: E402

FILES = ["func_math_exp.test", "func_math_ln.test", "func_math_log.test",
         "func_math_log10.test", "func_math_log2.test", "func_math_power.test"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--tester-source", type=Path, required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--jobs", type=int, choices=[1], required=True)
    parser.add_argument("--port", type=int, choices=range(56100, 56200), required=True)
    parser.add_argument("--label", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9_-]+", args.label):
        raise SystemExit("label must contain only letters, digits, underscore or hyphen")
    binary = args.binary.resolve()
    if not binary.is_relative_to(ROOT / "target") or not args.output.resolve().is_relative_to(ROOT):
        raise SystemExit("binary must be under target and output inside the worktree")
    if hashlib.sha256(binary.read_bytes()).hexdigest() != "bcdaf8c9dbb36a495cc8ff8030cb10135bcb871e8dc276ad42c2c49b7f9e3153":
        raise SystemExit("binary differs from the recorded 7e1fef5 baseline")
    tmp = ROOT / "target/scalar-math/official-tmp"
    tmp.mkdir(parents=True, exist_ok=True)
    java_home = tmp / "java-home"
    java_home.mkdir(exist_ok=True)
    os.environ["TMPDIR"] = str(tmp)
    tempfile.tempdir = str(tmp)
    # Probe availability. If another process races for the port, the runner
    # records startup failure as infrastructure, never as an SQL pass.
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", args.port))
    popen = mo_regression.subprocess.Popen

    def fixed_port(command, *positional, **kwargs):
        command = list(command)
        if len(command) > 1 and command[0] == str(binary) and command[1] == "serve":
            index = command.index("--listen")
            if command[index + 1] != "127.0.0.1:0":
                raise RuntimeError("unexpected server listen address")
            command[index + 1] = f"127.0.0.1:{args.port}"
        elif command and command[0] == "java":
            command[1:1] = [f"-Djava.io.tmpdir={tmp}", f"-Duser.home={java_home}"]
        return popen(command, *positional, **kwargs)

    mo_regression.subprocess.Popen = fixed_port
    records = []
    for index, name in enumerate(FILES):
        label = f"{args.label}-{index:02d}"
        options = argparse.Namespace(mo_source=args.mo_source, tester_source=args.tester_source,
                                     binary=binary, scope="function/" + name, label=label,
                                     timeout=180, quiet=True, fixture_user="fixture")
        print(f"running {name} on 127.0.0.1:{args.port}", flush=True)
        try:
            mo_regression.run(options)
            path = ROOT / "target/mo-regression" / label
            report = json.loads((path / "summary.json").read_text())
            errors = (path / "error.txt").read_text() if (path / "error.txt").exists() else ""
            actual = Counter(block.split("[ACTUAL RESULT]:\n", 1)[1].splitlines()[0]
                             for block in errors.split("[ERROR]\n")
                             if "[ACTUAL RESULT]:\n" in block)
            records.append({"scope": options.scope, "status": report["status"],
                            "summary": report.get("summary"), "files": report.get("files", []),
                            "unreported_files": report.get("unreported_files", []),
                            "unexecuted_files": report.get("unexecuted_files", []),
                            "infrastructure_errors": report.get("infrastructure_errors", []),
                            "result_parser_diagnostics": report.get("result_parser_diagnostics", []),
                            "timed_out": report.get("timed_out"),
                            "tester_exit_code": report.get("tester_exit_code"),
                            "mo_revision": report["mo_revision"],
                            "tester_revision": report["tester_revision"],
                            "case_result_sha256": report["case_result_sha256"],
                            "tester_classes_and_jars_sha256": report["tester_classes_and_jars_sha256"],
                            "tester_diff_sha256": report["tester_diff_sha256"],
                            "mismatch_actual_first_lines": dict(actual),
                            "first_mismatches": json.loads((path / "first-mismatches.json").read_text())})
        except Exception as exc:
            records.append({"scope": options.scope, "status": "blocked", "summary": None,
                            "unexecuted_files": [options.scope],
                            "infrastructure_errors": [f"{type(exc).__name__}: {exc}"]})
    result = {"baseline_commit": "7e1fef5c276b872c3db73c7a207f678ac180dce2",
              "baseline_binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
              "wrapper_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              "note": "Original SQL files against the baseline; isolated math probe is not wired in.",
              "jobs": args.jobs, "listen": f"127.0.0.1:{args.port}", "files": records}
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps({"files": [{"scope": r["scope"], "status": r["status"],
                                  "summary": r.get("summary"),
                                  "infrastructure_errors": len(r.get("infrastructure_errors", [])),
                                  "unexecuted_files": r.get("unexecuted_files", [])}
                                 for r in records], "output": str(args.output)}, indent=2))
    if any(r["status"] != "passed" or r.get("infrastructure_errors") for r in records):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
