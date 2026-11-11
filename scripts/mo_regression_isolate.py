#!/usr/bin/env python3
"""Rerun each abnormal domain file on the suite's frozen binary."""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
from pathlib import Path
import re

from mo_regression import ROOT, run
from mo_regression_report import digest
from mo_regression_suite import inventory


def selected_files(files):
    return sorted(item["file"] for item in files if item.get("counts", {}).get("abnormal", 0))


def validate_records(records, selected):
    names = [record["scope"] for record in records]
    if len(set(names)) != len(names) or not set(names) <= set(selected):
        raise ValueError("unexpected or duplicate isolated record")
    return set(names)


def write_json(path, value):
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n")
    temporary.replace(path)


def isolate(args):
    root = ROOT / "target/mo-regression"
    suite = root / args.suite_label
    binary = suite / "mors"
    summary = json.loads((suite / "summary.json").read_text())
    cases = json.loads((suite / "inventory.json").read_text())
    if cases != inventory(args.mo_source.resolve() / "test/distributed/cases"):
        raise ValueError("official case/result inventory differs from the suite")
    if digest(binary) != summary["binary_sha256"]:
        raise ValueError("suite binary differs from its recorded digest")
    files = json.loads((suite / "files.json").read_text())
    case_map = {item["file"]: item for item in cases}
    file_map = {item["file"]: item for item in files}
    if (len(case_map) != len(cases) or len(file_map) != len(files)
            or set(case_map) != set(file_map)
            or any(file_map[name].get(key) != item.get(key) for name, item in case_map.items()
                   for key in ("case_sha256", "result_sha256"))):
        raise ValueError("suite file results differ from its inventory")
    selected = selected_files(files)
    output = root / args.label
    output.mkdir(parents=True, exist_ok=True)
    manifest = {"suite": args.suite_label, "binary_sha256": digest(binary),
                "inventory_sha256": digest(suite / "inventory.json"),
                "files_sha256": digest(suite / "files.json")}
    manifest_path = output / "run.json"
    if manifest_path.exists():
        if json.loads(manifest_path.read_text()) != manifest:
            raise ValueError("existing isolated run has different inputs")
    else:
        if any(output.iterdir()):
            raise ValueError("isolated output exists without a run manifest")
        write_json(manifest_path, manifest)
    records_path = output / "records.json"
    records = json.loads(records_path.read_text()) if records_path.exists() else []
    done = validate_records(records, selected)

    def one(index, scope):
        label = f"{args.label}-{index:03d}"
        result_path = root / label / "summary.json"
        options = argparse.Namespace(mo_source=args.mo_source, tester_source=args.tester_source,
                                     binary=binary, scope=scope, label=label,
                                     timeout=args.timeout, quiet=True, fixture_user="fixture")
        try:
            # An interrupted orchestrator may already have a completed report.
            if not result_path.exists():
                run(options)
            result = json.loads(result_path.read_text())
            if result.get("scope") != scope or result.get("binary_sha256") != manifest["binary_sha256"]:
                raise ValueError("isolated report does not match its scope or binary")
            result["evidence"] = label
        except Exception as error:
            result = {"scope": scope, "status": "blocked", "error": f"{type(error).__name__}: {error}",
                      "files": [], "evidence": label}
        return result

    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        futures = [pool.submit(one, i, scope) for i, scope in enumerate(selected) if scope not in done]
        for future in as_completed(futures):
            record = future.result()
            records.append(record)
            write_json(records_path, sorted(records, key=lambda item: item["scope"]))
            print(json.dumps({"scope": record["scope"], "status": record["status"],
                              "finished": len(records), "selected": len(selected)}), flush=True)
    if not records_path.exists():
        write_json(records_path, records)
    blocked = sum(record["status"] == "blocked" for record in records)
    timed_out = sum(bool(record.get("timed_out")) for record in records)
    unreported = sum(bool(record.get("unreported_files")) for record in records)
    infrastructure = sum(bool(record.get("error") or record.get("file_infrastructure_errors")
                              or record.get("global_infrastructure_errors")
                              or record.get("result_parser_diagnostics")) for record in records)
    print(json.dumps({"selected": len(selected), "recorded": len(records), "blocked": blocked,
                      "timed_out": timed_out, "unreported": unreported,
                      "infrastructure_errors": infrastructure}))
    return 1 if blocked or timed_out or unreported or infrastructure else 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--tester-source", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--suite-label", required=True)
    parser.add_argument("--label", required=True)
    parser.add_argument("--timeout", type=int, default=300)
    parser.add_argument("--jobs", type=int, choices=range(1, 5), default=2)
    args = parser.parse_args()
    if any(not re.fullmatch(r"[a-zA-Z0-9_-]+", label) for label in (args.suite_label, args.label)):
        parser.error("invalid label")
    if args.timeout < 1 or args.label == args.suite_label:
        parser.error("timeout must be positive and isolated label must differ from suite label")
    raise SystemExit(isolate(args))
