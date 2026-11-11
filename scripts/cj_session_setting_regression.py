#!/usr/bin/env python3
"""Run selected unchanged MO cases serially through the existing official runner."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import mo_regression

ROOT = Path(__file__).resolve().parents[1]
LEDGER = ROOT / "compatibility/results/2026-11-12-full-case-ledger-macos-arm64.json"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None


def classification(record):
    if (record.get("error") or record.get("timed_out") or record.get("infrastructure_errors")
            or record.get("result_parser_diagnostics") or record.get("tester_exit_code") not in (0, 1)):
        return "infrastructure_error"
    files = record.get("files", [])
    if len(files) != 1 or record.get("unexecuted_files") or record.get("unreported_files"):
        return "unexecuted"
    result = files[0]
    counts = ("total", "success", "failed", "ignored", "abnormal")
    summary = record.get("summary")
    if (result["total"] != sum(result[k] for k in counts[1:])
            or not summary or any(summary[k] != result[k] for k in counts)
            or (record.get("scope") and result["file"].removeprefix("cases/") != record["scope"])):
        return "infrastructure_error"
    if result["abnormal"]:
        return "abnormal"
    if result["failed"]:
        return "failed"
    if not result["success"]:
        return "upstream_ignored" if result["ignored"] else "unexecuted"
    if record.get("tester_exit_code") != 0:
        return "infrastructure_error"
    return "passed_with_upstream_ignored" if result["ignored"] else "passed"


def guard_preserved(record, baseline):
    counts = record.get("summary") or {}
    old = baseline["counts"]
    return (record["classification"] in ("passed", "passed_with_upstream_ignored")
            and counts.get("total") == old["total"]
            and counts.get("success", -1) >= old["success"]
            and counts.get("ignored", old["ignored"] + 1) <= old["ignored"])


def exit_code(summary):
    return int(bool(summary["guard_regressions"]) or any(
        status != "passed" and count for status, count in summary["status_counts"].items()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--tester-source", type=Path, required=True)
    parser.add_argument("--binary", type=Path, default=ROOT / "bin/mors")
    parser.add_argument("--label", required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--scope", action="append", default=[])
    parser.add_argument("--guard", action="store_true")
    parser.add_argument("--jobs", type=int, choices=[1], required=True)
    parser.add_argument("--timeout", type=int, default=90)
    args = parser.parse_args()
    if not re.fullmatch(r"[a-zA-Z0-9_-]+", args.label):
        parser.error("invalid label")
    if not 55200 <= args.port <= 55299:
        parser.error("port must be in 55200-55299")
    if not args.scope and not args.guard:
        parser.error("select a scope or --guard")
    ledger = json.loads(LEDGER.read_text())
    baseline = {item["file"]: item for item in ledger["files"]}
    guards = {name for name, row in baseline.items()
              if row["status"] in ("passed", "passed_with_upstream_ignored")}
    scopes = list(dict.fromkeys([*args.scope, *(sorted(guards) if args.guard else [])]))
    if any(scope not in baseline for scope in scopes):
        parser.error("all scopes must be individual original files in the ledger")
    case_root = args.mo_source.resolve() / "test/distributed/cases"
    for scope in scopes:
        case = case_root / scope
        if (digest(case) != baseline[scope]["case_sha256"]
                or digest(case.with_suffix(".result")) != baseline[scope]["result_sha256"]):
            parser.error(f"case or result differs from the pinned ledger: {scope}")
    private_tmp = ROOT / "target" / (args.label + "-tmp")
    private_tmp.mkdir(parents=True, exist_ok=False)
    tempfile.tempdir = str(private_tmp)
    os.environ["TMPDIR"] = str(private_tmp)
    output = ROOT / "target/mo-regression" / args.label
    output.mkdir(parents=True, exist_ok=False)
    binary = args.binary.resolve()
    if not binary.is_relative_to(ROOT / "target") and binary != (ROOT / "bin/mors").resolve():
        parser.error("binary must be in this worktree's target or bin/mors")
    original_popen = subprocess.Popen
    servers = 0

    def fixed_port_popen(command, *popen_args, **kwargs):
        nonlocal servers
        if isinstance(command, list) and len(command) > 2 and command[0] == str(binary) and command[1] == "serve":
            command = command.copy()
            index = command.index("--listen") + 1
            if command[index] != "127.0.0.1:0":
                raise RuntimeError("unexpected listener in original runner")
            command[index] = f"127.0.0.1:{args.port}"
            servers += 1
        return original_popen(command, *popen_args, **kwargs)

    subprocess.Popen = fixed_port_popen
    records = []
    for index, scope in enumerate(scopes):
        label = f"{args.label}-{index:03d}"
        options = argparse.Namespace(mo_source=args.mo_source, tester_source=args.tester_source,
                                     binary=binary, scope=scope, label=label,
                                     timeout=args.timeout, quiet=True, fixture_user="fixture")
        before = servers
        try:
            mo_regression.run(options)
            folder = ROOT / "target/mo-regression" / label
            record = json.loads((folder / "summary.json").read_text())
            if servers != before + 1:
                record["error"] = "runner did not launch exactly one bounded-port server"
            record["classification"] = classification(record)
            mismatches = folder / "first-mismatches.json"
            record["first_mismatches"] = json.loads(mismatches.read_text()) if mismatches.exists() else []
            record["artifact_sha256"] = {name: digest(folder / name) for name in
                                         ("report.txt", "error.txt", "success.txt", "tester.log", "server.log")}
        except Exception as error:
            record = {"scope": scope, "classification": "infrastructure_error",
                      "error": f"{type(error).__name__}: {error}"}
        record["guard"] = scope in guards
        record["guard_preserved"] = guard_preserved(record, baseline[scope]) if scope in guards else None
        record["baseline_status"] = baseline[scope]["status"]
        record["baseline_counts"] = baseline[scope]["counts"]
        record["case_sha256"] = baseline[scope]["case_sha256"]
        record["result_sha256"] = baseline[scope]["result_sha256"]
        record["evidence"] = label
        records.append(record)
        (output / "records.json").write_text(json.dumps(records, indent=2, ensure_ascii=False) + "\n")
        print(json.dumps({"file": scope, "status": record["classification"],
                          "counts": record.get("summary"), "error": record.get("error")}, ensure_ascii=False), flush=True)
    summary = {"port": args.port, "jobs": args.jobs, "binary_sha256": digest(binary),
               "selected": len(scopes), "status_counts": {status: sum(r["classification"] == status for r in records)
                   for status in ("passed", "passed_with_upstream_ignored", "failed", "upstream_ignored", "abnormal", "unexecuted", "infrastructure_error")},
               "guard_files": len(guards & set(scopes)), "records": records}
    summary["guard_regressions"] = [row["scope"] for row in records
                                    if row["guard"] and not row["guard_preserved"]]
    (output / "summary.json").write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps({k: v for k, v in summary.items() if k != "records"}, ensure_ascii=False), flush=True)
    return exit_code(summary)


if __name__ == "__main__":
    raise SystemExit(main())
