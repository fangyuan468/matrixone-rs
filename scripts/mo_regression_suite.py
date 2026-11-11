#!/usr/bin/env python3
"""Run every top-level MO case domain with a fresh engine/JVM; preserve blocked domains."""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import hashlib
import json
from pathlib import Path
import re
import shutil

from mo_regression import ROOT, case_name, first_mismatches, run


def inventory(case_root):
    files = sorted(p for p in case_root.rglob("*") if p.suffix in {".sql", ".test"})
    return [{"file": str(p.relative_to(case_root)),
             "case_sha256": hashlib.sha256(p.read_bytes()).hexdigest(),
             "result_sha256": (hashlib.sha256(p.with_suffix(".result").read_bytes()).hexdigest()
                               if p.with_suffix(".result").is_file() else None)} for p in files]


def file_outcomes(cases, records):
    """Preserve missing files and infrastructure separately from SQL comparisons."""
    outcomes = {case["file"]: dict(case, status="unexecuted", infrastructure_blocked=True)
                for case in cases}
    for record in records:
        for entry in record.get("files", []):
            name = case_name(entry["file"])
            if name not in outcomes:
                raise ValueError(f"tester reported a file outside inventory: {name}")
            if entry["failed"]:
                status = "failed"
            elif entry["abnormal"]:
                status = "abnormal"
            elif entry["success"]:
                status = "passed"
            elif entry["ignored"] or name in record.get("upstream_skipped_files", []):
                status = "upstream_ignored"
            else:
                status = "unexecuted"
            outcomes[name].update(status=status, counts={k: entry[k] for k in
                                  ["total", "success", "failed", "ignored", "abnormal"]},
                                  infrastructure_blocked=bool(record.get("error")
                                      or record.get("timed_out")
                                      or record.get("global_infrastructure_errors", record.get("infrastructure_errors"))
                                      or name in record.get("file_infrastructure_errors", {})
                                      or record.get("result_parser_diagnostics")),
                                  evidence=record["evidence"])
        for name in record.get("unreported_files", []):
            if name in outcomes:
                outcomes[name].update(evidence=record["evidence"],
                                      reason=record.get("error", "no official file report"))
    return list(outcomes.values())


def suite(args):
    output = ROOT / "target/mo-regression" / args.label
    output.mkdir(parents=True, exist_ok=False)
    binary = output / "mors"
    shutil.copy2(ROOT / "bin/mors", binary)
    case_root = args.mo_source.resolve() / "test/distributed/cases"
    cases = inventory(case_root)
    (output / "inventory.json").write_text(json.dumps(cases, indent=2) + "\n")
    results = {p.with_suffix(".result") for p in case_root.rglob("*")
               if p.suffix in {".sql", ".test"}}
    orphan_results = sorted(str(p.relative_to(case_root)) for p in case_root.rglob("*.result")
                            if p not in results)
    scopes = sorted(p.name for p in case_root.iterdir()
                    if (p.is_dir() and any(f.suffix in {".sql", ".test"} for f in p.rglob("*")))
                    or p.suffix in {".sql", ".test"})
    records = []

    def domain(index, scope):
        label = f"{args.label}-{index:03d}"
        options = argparse.Namespace(mo_source=args.mo_source, tester_source=args.tester_source,
                                     binary=binary, scope=scope, label=label,
                                     timeout=args.timeout, quiet=True, fixture_user="fixture")
        try:
            run(options)
            result = json.loads((ROOT / "target/mo-regression" / label / "summary.json").read_text())
            result["evidence"] = label
        except Exception as error:
            result = {"scope": scope, "status": "blocked", "error": str(error), "evidence": label}
        return result

    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        pending = [pool.submit(domain, i, scope) for i, scope in enumerate(scopes)]
        for future in as_completed(pending):
            result = future.result()
            records.append(result)
            print(json.dumps({"scope": result["scope"], "status": result["status"],
                              "summary": result.get("summary")}), flush=True)
            # Incremental evidence survives interruption of the orchestration process.
            (output / "domains.json").write_text(json.dumps(sorted(records, key=lambda r: r["scope"]), indent=2) + "\n")
    counts = {key: sum((record.get("summary") or {}).get(key, 0) for record in records)
              for key in ["total", "success", "failed", "ignored", "abnormal"]}
    outcomes = file_outcomes(cases, records)
    (output / "files.json").write_text(json.dumps(outcomes, indent=2) + "\n")
    summary = {"status": "passed" if all(r["status"] == "passed" for r in records) else "failed",
               "isolation": "fresh engine and official tester per top-level domain; not cross-domain validation",
               "domains": len(scopes), "reported_domains": len(records),
               "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
               "selected_case_files": len(cases),
               "missing_results": [c["file"] for c in cases if c["result_sha256"] is None],
               "orphan_results": orphan_results,
               "file_status_counts": {status: sum(f["status"] == status for f in outcomes)
                                      for status in ["passed", "failed", "upstream_ignored", "abnormal", "unexecuted"]},
               "infrastructure_blocked_files": sum(f["infrastructure_blocked"] for f in outcomes),
               "summary": counts,
               "blocked_domains": [r["scope"] for r in records if r["status"] == "blocked"],
               "domains_without_summary": [r["scope"] for r in records if r.get("summary") is None],
               "timed_out_domains": [r["scope"] for r in records if r.get("timed_out")],
               "files_without_comparison": sum(not f.get("counts") or not
                   (f["counts"]["success"] + f["counts"]["failed"]) for f in outcomes)}
    mismatches = []
    for record in sorted(records, key=lambda r: r["scope"]):
        errors = ROOT / "target/mo-regression" / record["evidence"] / "error.txt"
        if errors.exists():
            mismatches.extend(first_mismatches(errors.read_text()))
    (output / "first-mismatches.json").write_text(json.dumps(mismatches, indent=2) + "\n")
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))
    print(f"Evidence: {output}")
    return 0 if summary["status"] == "passed" else 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--tester-source", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--label", required=True)
    parser.add_argument("--timeout", type=int, default=90, help="seconds per domain")
    parser.add_argument("--jobs", type=int, choices=range(1, 5), default=2)
    args = parser.parse_args()
    if not re.fullmatch(r"[a-zA-Z0-9_-]+", args.label):
        parser.error("invalid label")
    raise SystemExit(suite(args))
