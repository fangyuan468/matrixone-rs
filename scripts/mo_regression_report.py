#!/usr/bin/env python3
"""Combine a domain suite and isolated abnormal reruns without hiding failures."""
import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
import re

from mo_regression import ROOT, case_name
from mo_regression_suite import file_outcomes, inventory

COUNT_KEYS = ("total", "success", "failed", "ignored", "abnormal")
ARTIFACTS = ("summary.json", "report.txt", "tester.log", "error.txt", "success.txt",
             "tester.patch", "java-version.txt")
ERROR_BLOCK = re.compile(
    r"\[SCRIPT   FILE\]: (.*?)\n\[ROW    NUMBER\]: \d+\n"
    r"\[SQL STATEMENT\]: (.*?)\n\[EXPECT RESULT\]:\n.*?\n"
    r"\[ACTUAL RESULT\]:\n(.*)", re.S)


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def scope_digest(case_root, scope):
    selection = (case_root / scope).resolve()
    if not selection.is_relative_to(case_root.resolve()) or not selection.exists():
        raise ValueError(f"invalid case scope: {scope}")
    paths = [selection] if selection.is_file() else sorted(selection.rglob("*"))
    cases = [path for path in paths if path.suffix in {".sql", ".test"}]
    result = hashlib.sha256()
    for case in cases:
        for artifact in (case, case.with_suffix(".result")):
            result.update(str(artifact.relative_to(case_root.resolve())).encode() + b"\0")
            result.update(artifact.read_bytes() if artifact.exists() else b"<missing>")
    return len(cases), result.hexdigest()


def merge(cases, domain_files, records):
    """Use only completed isolated reports; explicitly retain absent reruns."""
    case_map = {case["file"]: case for case in cases}
    original = {item["file"]: item for item in domain_files}
    if (len(case_map) != len(cases) or len(original) != len(domain_files)
            or set(case_map) != set(original)
            or any(original[name].get(key) != case.get(key) for name, case in case_map.items()
                   for key in ("case_sha256", "result_sha256"))):
        raise ValueError("suite inventory and file outcomes do not match")
    selected = {name for name, item in original.items() if item.get("counts", {}).get("abnormal", 0)}
    mixed = dict(original)
    seen = set()
    for record in records:
        name = record["scope"]
        if name not in selected or name in seen:
            raise ValueError(f"unexpected or duplicate isolated rerun: {name}")
        seen.add(name)
        outcome = file_outcomes([case_map[name]], [record])[0]
        if not record.get("files"):
            outcome.update(evidence=record["evidence"], infrastructure_blocked=True,
                           reason=record.get("error", "no official file report"))
        mixed[name] = outcome
    return original, mixed, sorted(selected - seen)


def summarize(files):
    return {
        "files": dict(Counter(item["status"] for item in files)),
        "statements": {key: sum(item.get("counts", {}).get(key, 0) for item in files)
                       for key in COUNT_KEYS},
        "files_with_abnormal": sum(bool(item.get("counts", {}).get("abnormal", 0)) for item in files),
        "files_without_comparison": sum(not (item.get("counts", {}).get("success", 0)
                                             + item.get("counts", {}).get("failed", 0)) for item in files),
        "infrastructure_error_files": sorted(item["file"] for item in files
                                             if item.get("infrastructure_blocked")),
    }


def slim(record, root):
    keys = ("scope", "case_result_sha256", "binary_sha256", "tester_classes_and_jars_sha256",
            "tester_diff_sha256", "fixture_user", "fixture_password_source", "timed_out", "tester_exit_code", "seconds",
            "status", "error", "summary", "metadata_compared", "known_issue_blocks_ignored",
            "unreported_files", "unexecuted_files",
            "upstream_skipped_files", "file_infrastructure_errors", "global_infrastructure_errors",
            "result_parser_diagnostics", "evidence")
    result = {key: record[key] for key in keys if key in record}
    directory = root / record["evidence"]
    result["artifact_sha256"] = {name: digest(directory / name) for name in ARTIFACTS
                                 if (directory / name).is_file()}
    return result


def ddl_clusters(files, root):
    by_evidence = defaultdict(set)
    for name, item in files.items():
        if "evidence" in item:
            by_evidence[item["evidence"]].add(name)
    counts = Counter()
    names_by_error = defaultdict(set)
    for evidence, names in by_evidence.items():
        path = root / evidence / "error.txt"
        if not path.is_file():
            continue
        for block in path.read_text(errors="replace").split("[ERROR]\n"):
            match = ERROR_BLOCK.search(block)
            if not match:
                continue
            name, sql, actual = match.groups()
            name = case_name(name)
            if name not in names or not re.match(r"\s*(?:CREATE|ALTER)\s+TABLE\b", sql, re.I):
                continue
            message = actual.strip().split("\n", 1)[0]
            if "not implemented" not in message:
                continue
            labels = [message]
            for kind in ("DATETIME", "TIMESTAMP"):
                if re.fullmatch(rf"type {kind}(?:\(\d+\))? is not implemented", message, re.I):
                    labels.append(f"type {kind} with any declared precision is not implemented")
            if message == "column option is not implemented" and re.search(r"\bDEFAULT\b", sql, re.I):
                labels.append("column option is not implemented; DDL text contains DEFAULT")
            for label in labels:
                counts[label] += 1
                names_by_error[label].add(name)
    return [{"actual": label, "statements": count, "files": len(names_by_error[label])}
            for label, count in counts.most_common()]


def build_report(suite, isolated, case_root, root):
    cases = json.loads((suite / "inventory.json").read_text())
    if cases != inventory(case_root):
        raise ValueError("official case/result inventory changed since the suite began")
    domain_files = json.loads((suite / "files.json").read_text())
    domains = json.loads((suite / "domains.json").read_text())
    suite_summary = json.loads((suite / "summary.json").read_text())
    records = json.loads((isolated / "records.json").read_text())
    binary_hash = digest(suite / "mors")
    if binary_hash != suite_summary["binary_sha256"] or any(
            record.get("binary_sha256", binary_hash) != binary_hash for record in domains + records):
        raise ValueError("suite and rerun binary hashes differ")
    for record in domains + records:
        if "case_result_sha256" in record:
            count, recorded_hash = scope_digest(case_root, record["scope"])
            if (count != record.get("case_files") or recorded_hash != record["case_result_sha256"]
                    or not record.get("metadata_compared")):
                raise ValueError(f"changed input or disabled metadata comparison: {record['scope']}")
    original, mixed, pending = merge(cases, domain_files, records)
    domain_summary = summarize(original.values())
    if domain_summary["statements"] != suite_summary["summary"]:
        raise ValueError("domain file counts differ from suite totals")
    keys = ("mo_revision", "tester_revision", "tester_classes_and_jars_sha256", "tester_diff_sha256")
    revisions = {key: sorted({record[key] for record in domains + records if key in record})
                 for key in keys}
    if any(len(values) > 1 for values in revisions.values()):
        raise ValueError("upstream or tester revision differs between reports")
    status = lambda item: {key: value for key, value in item.items()
                           if key not in ("file", "case_sha256", "result_sha256")}
    return {
        "description": ("Unchanged official cases/results with metadata comparison. Each domain has a "
                        "fresh engine/JVM. Mixed results substitute isolated abnormal-file reruns and "
                        "are not a single cross-domain run; infrastructure errors overlap file status."),
        "revisions": revisions, "binary_sha256": binary_hash,
        "suite_label": suite.name, "isolated_label": isolated.name,
        "orphan_results": suite_summary["orphan_results"],
        "pending_isolated_reruns": pending,
        "domain_summary": domain_summary, "mixed_summary": summarize(mixed.values()),
        "domains": [slim(record, root) for record in sorted(domains, key=lambda r: r["scope"])],
        "isolated_reruns": [slim(record, root) for record in sorted(records, key=lambda r: r["scope"])],
        "ddl_error_clusters": ddl_clusters(mixed, root),
        "files": [dict(case, domain=status(original[case["file"]]), mixed=status(mixed[case["file"]]))
                  for case in cases],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite-label", required=True)
    parser.add_argument("--isolated-label", required=True)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if any(not re.fullmatch(r"[a-zA-Z0-9_-]+", label)
           for label in (args.suite_label, args.isolated_label)):
        parser.error("invalid evidence label")
    root = ROOT / "target/mo-regression"
    report = build_report(root / args.suite_label, root / args.isolated_label,
                          args.mo_source / "test/distributed/cases", root)
    args.output.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps({key: report[key] for key in ("binary_sha256", "domain_summary", "mixed_summary",
                                                  "pending_isolated_reruns", "ddl_error_clusters")}, indent=2))
    return 1 if report["pending_isolated_reruns"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
