#!/usr/bin/env python3
"""Run every top-level MO case domain with a fresh engine/JVM; preserve blocked domains."""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import hashlib
import json
from pathlib import Path
import re
import shutil

from mo_regression import (DEFAULT_ISOLATION, ROOT, assess, case_files, case_name, case_result_digest,
                           comment_only_files, first_mismatches, isolation_argument, local_run_options,
                           parse_report, run, session_fixture_password)

COUNT_KEYS = ("total", "success", "failed", "ignored", "abnormal")

# The pinned MO bootstraps root and dump as system administrators. Each
# disposable domain here declares exactly one of those identities explicitly.
SYSTEM_SESSION_FIXTURES = {
    "ddl": "dump",
    "git4data": "root",
    "join": "dump",
    "optimistic": "dump",
    "pessimistic_transaction": "dump",
    "security": "dump",
    "tenant": "root",
}


def domain_options(args, *, case_root, binary, scope, label):
    options = local_run_options(args, binary=binary, scope=scope, label=label)
    if fixture := SYSTEM_SESSION_FIXTURES.get(scope):
        session_fixture_password(case_root / scope, fixture, domain=True)
        options.fixture_user = fixture
        options.fixture_password_from_session = True
        options.domain_session_fixture = True
    return options


def validate_run_report(report, options, case_root, paths, binary_hash):
    if (report.get("scope") != options.scope or report.get("binary_sha256") != binary_hash
            or report.get("transaction_isolation") != options.transaction_isolation
            or report.get("case_files") != len(paths)
            or report.get("case_result_sha256") != case_result_digest(case_root, paths)
            or not report.get("metadata_compared")):
        raise ValueError("report scope, binary, isolation or case/result inputs differ")
    if (getattr(options, "domain_session_fixture", False)
            and (report.get("fixture_user") != options.fixture_user
                 or report.get("fixture_password_source") != "case-session")):
        raise ValueError("report fixture differs from the planned system session")
    names = [case_name(entry["file"]) for entry in report["files"]]
    expected = [str(path.relative_to(case_root)) for path in paths]
    if len(set(names)) != len(names) or not set(names) <= set(expected):
        raise ValueError("unexpected or duplicate file report")
    if report["status"] not in {"passed", "failed", "blocked"}:
        raise ValueError("unexpected report status")
    entries = report["files"] + ([report["summary"]] if report.get("summary") is not None else [])
    if any(type(entry.get(key)) is not int or entry[key] < 0 for entry in entries for key in COUNT_KEYS):
        raise ValueError("invalid report counts")
    claimed_empty = report.get("no_statement_files", [])
    if report["status"] == "passed" or claimed_empty:
        entries = [{**(report["summary"] or {}), "file": "SUMMARY"}, *report["files"]]
        errors = any(report.get(key) for key in ("error", "file_infrastructure_errors",
                     "global_infrastructure_errors", "infrastructure_errors", "result_parser_diagnostics"))
        log, comment_only = "", ()
        if claimed_empty:
            evidence = ROOT / "target/mo-regression" / options.label
            raw_report = (evidence / "report.txt").read_text()
            if not raw_report.endswith("\n") or parse_report(raw_report) != entries:
                raise ValueError("zero-statement classification requires a complete tester report")
            log = (evidence / "tester.log").read_text()
            comment_only = comment_only_files(case_root, paths)
        checked = assess(entries, expected, report["timed_out"], report["tester_exit_code"],
                         report.get("upstream_skipped_files", []), tester_log=log, comment_only=comment_only)
        if (checked["status"] != report["status"] or checked["no_statement_files"] != claimed_empty
                or checked["unreported_files"] != report.get("unreported_files", [])
                or checked["unexecuted_files"] != report.get("unexecuted_files", []) or errors):
            if report["status"] == "passed":
                raise ValueError("passed report lacks a complete, successful comparison")
            raise ValueError("report lacks complete zero-statement evidence")


def inventory(case_root):
    case_root = case_root.resolve()
    files = case_files(case_root, ".")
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
            elif name in record.get("no_statement_files", []):
                status = "no_statements"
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
                if name in record.get("completed_before_timeout", {}):
                    outcomes[name]["completed_before_timeout"] = record["completed_before_timeout"][name]
    return list(outcomes.values())


def suite(args):
    output = ROOT / "target/mo-regression" / args.label
    output.mkdir(parents=True, exist_ok=False)
    binary = output / "mors"
    shutil.copy2(ROOT / "bin/mors", binary)
    case_root = args.mo_source.resolve() / "test/distributed/cases"
    cases = inventory(case_root) if case_root.is_dir() else []
    (output / "inventory.json").write_text(json.dumps(cases, indent=2) + "\n")
    results = {(case_root / case["file"]).with_suffix(".result") for case in cases}
    orphan_results = sorted(str(p.relative_to(case_root)) for p in case_root.rglob("*.result")
                            if p not in results)
    scopes = sorted({Path(case["file"]).parts[0] for case in cases})
    missing_results = [case["file"] for case in cases if case["result_sha256"] is None]
    binary_hash = hashlib.sha256(binary.read_bytes()).hexdigest()
    records = []

    def domain(index, scope):
        label = f"{args.label}-{index:03d}"
        try:
            options = domain_options(args, case_root=case_root, binary=binary, scope=scope, label=label)
            paths = case_files(case_root, scope)
            rc = run(options)
            result = json.loads((ROOT / "target/mo-regression" / label / "summary.json").read_text())
            validate_run_report(result, options, case_root, paths, binary_hash)
            if (rc == 0) != (result["status"] == "passed"):
                raise ValueError("runner exit code differs from report status")
            result["evidence"] = label
        except Exception as error:
            result = {"scope": scope, "status": "blocked", "error": str(error), "evidence": label,
                      "unreported_files": [case["file"] for case in cases
                                           if Path(case["file"]).parts[0] == scope]}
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
    if not records:
        (output / "domains.json").write_text("[]\n")
    counts = {key: sum((record.get("summary") or {}).get(key, 0) for record in records)
              for key in COUNT_KEYS}
    outcomes = file_outcomes(cases, records)
    (output / "files.json").write_text(json.dumps(outcomes, indent=2) + "\n")
    errors = []
    if not cases:
        errors.append("official case inventory is empty or missing")
    if missing_results:
        errors.append("official expected results are missing")
    if cases and inventory(case_root) != cases:
        errors.append("official case/result inventory changed during the suite")
    if sorted(record["scope"] for record in records) != scopes:
        errors.append("domain reports differ from planned scopes")
    if not counts["success"] + counts["failed"]:
        errors.append("no SQL comparisons reported")
    status = ("passed" if not errors and all(r["status"] == "passed" for r in records)
              and all(f["status"] in {"passed", "upstream_ignored", "no_statements"} for f in outcomes)
              else "failed")
    summary = {"status": status, "validation_errors": errors,
               "isolation": "fresh engine and official tester per top-level domain; not cross-domain validation",
               "domains": len(scopes), "reported_domains": len(records),
               "binary_sha256": binary_hash,
               "transaction_isolation": getattr(args, "transaction_isolation", DEFAULT_ISOLATION),
               "selected_case_files": len(cases),
               "missing_results": missing_results,
               "orphan_results": orphan_results,
               "file_status_counts": {status: sum(f["status"] == status for f in outcomes)
                                      for status in ["passed", "failed", "upstream_ignored", "no_statements",
                                                     "abnormal", "unexecuted"]},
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
    isolation_argument(parser)
    args = parser.parse_args()
    if not re.fullmatch(r"[a-zA-Z0-9_-]+", args.label):
        parser.error("invalid label")
    raise SystemExit(suite(args))
