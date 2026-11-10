#!/usr/bin/env python3
"""Run every top-level MO case domain with a fresh engine/JVM; preserve blocked domains."""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import hashlib
import json
from pathlib import Path
import re
import shutil

from mo_regression import ROOT, first_mismatches, run


def suite(args):
    output = ROOT / "target/mo-regression" / args.label
    output.mkdir(parents=True, exist_ok=False)
    binary = output / "mors"
    shutil.copy2(ROOT / "bin/mors", binary)
    case_root = args.mo_source.resolve() / "test/distributed/cases"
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
    summary = {"status": "passed" if all(r["status"] == "passed" for r in records) else "failed",
               "isolation": "fresh engine and official tester per top-level domain; not cross-domain validation",
               "domains": len(scopes), "reported_domains": len(records),
               "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
               "selected_case_files": sum(r.get("case_files", 0) for r in records),
               "summary": counts,
               "blocked_domains": [r["scope"] for r in records if r["status"] == "blocked"],
               "domains_without_summary": [r["scope"] for r in records if r.get("summary") is None],
               "timed_out_domains": [r["scope"] for r in records if r.get("timed_out")],
               "files_without_comparison": sum(len(r.get("unexecuted_files", [])) for r in records)}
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
