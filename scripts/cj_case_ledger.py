#!/usr/bin/env python3
"""Reconcile the frozen 2026-11-12 MO case evidence without rerunning it."""

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess


BASELINE = "7e1fef5c276b872c3db73c7a207f678ac180dce2"
MO_REVISION = "f964de9bf3494da9afed7e001f0b44ba23b6f8eb"
LONG_CASE = "pessimistic_transaction/select_for_update.sql"
LONG_EVIDENCE = "cj-select-for-update-300-20261112"
COUNTS = ("total", "success", "failed", "ignored", "abnormal")
STATUSES = (
    "passed", "passed_with_upstream_ignored", "failed", "upstream_ignored",
    "abnormal", "unexecuted", "infrastructure_error",
)

# These exact messages identify shared rejection sites, not independent root
# causes. Do not copy SQL or result text into the ledger.
SIGNALS = {
    "function is not implemented": "function_dispatch",
    "system variable assignment is not implemented": "system_variable_assignment",
    "statement contains unsupported clauses": "statement_shape_guard",
    "SQL statement is not implemented": "statement_dispatch",
    "expression is not implemented": "expression_dispatch",
    "joins, table aliases and table functions are not implemented": "table_reference_guard",
    "DDL in an explicit transaction is not implemented": "transactional_ddl_guard",
    "table system.statement_info does not exist": "statement_info_missing",
    "table mo_catalog.mo_user_defined_function does not exist": "udf_catalog_missing",
    "The mo-tester can not get valid connection to mo": "tester_connection",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def unique_index(records, key):
    index = {}
    for record in records:
        name = record[key]
        require(name not in index, f"duplicate {key}: {name}")
        index[name] = record
    return index


def file_name(name):
    return name.removeprefix("<workspace>/").removeprefix("cases/")


def report_counts(record):
    if record is None:
        return None
    values = {key: record[key] for key in COUNTS}
    require(all(isinstance(v, int) and v >= 0 for v in values.values()), "invalid count")
    require(values["total"] == sum(values[k] for k in COUNTS[1:]), "inconsistent report counts")
    return values


def classify(observation):
    """Assign one conservative status; preserve overlapping facts separately."""
    if observation["infrastructure_error"]:
        return "infrastructure_error"
    if observation.get("upstream_skipped"):
        return "upstream_ignored"
    counts = observation["counts"]
    if counts is None:
        return "unexecuted"
    success, failed, ignored, abnormal = (counts[k] for k in COUNTS[1:])
    if observation["timed_out"] or observation["reported_unexecuted"]:
        return "abnormal" if success or failed else "unexecuted"
    if (observation["phase"] != "first" and observation["reported_status"] not in (None, "passed")
            and not failed and not abnormal):
        return "abnormal" if success else "unexecuted"
    if not success and not failed:
        if abnormal or not counts["total"]:
            return "unexecuted"
        if ignored:
            return "upstream_ignored"
    if abnormal:
        return "abnormal"
    if failed:
        return "failed"
    if ignored:
        return "passed_with_upstream_ignored"
    if success:
        return "passed"
    raise ValueError("unclassifiable observation")


def latest_observation(observations):
    # A later timeout is still the latest observation; do not silently fall back
    # to an earlier report. A completed long retry is appended after it.
    require(bool(observations), "missing observations")
    return observations[-1]


def mismatch_signal(actual):
    """Label observed messages only; these patterns do not establish root cause."""
    actual = actual.strip()
    if actual in SIGNALS:
        return SIGNALS[actual]
    lower = actual.lower()
    if re.fullmatch(r"type .+ is not implemented", actual, flags=re.IGNORECASE):
        return "type_rejection_excluded"
    if re.fullmatch(r"table .+ does not exist", actual, flags=re.IGNORECASE):
        return "relation_missing_possible_cascade"
    if any(part in lower for part in ("syntax error", "parser error", "sql parser", "parse error", "parse sql")):
        return "parser_error_observed"
    if any(part in lower for part in ("not implemented", "not supported", "unsupported")):
        return "other_unsupported_observed"
    if lower.startswith(("error", "internal error", "unknown", "invalid", "no such", "column not found")):
        return "other_error_observed"
    return "unclassified_difference"


def summarize_mismatch(item, artifact, artifact_hash):
    if item is None:
        return None
    actual = item["actual"].strip()
    return {
        "row": item["row"],
        "signal": mismatch_signal(actual),
        "statement_sha256": sha256(item["sql"].encode()),
        "expected_sha256": sha256(item["expected"].encode()),
        "actual_sha256": sha256(item["actual"].encode()),
        "artifact": artifact,
        "artifact_sha256": artifact_hash,
    }


def aggregate_digest(case_root, files):
    digest = hashlib.sha256()
    for path in files:
        for artifact in (path, path.with_suffix(".result")):
            digest.update(str(artifact.relative_to(case_root)).encode() + b"\0")
            digest.update(artifact.read_bytes() if artifact.exists() else b"<missing>")
    return digest.hexdigest()


def verify_inputs(case_root, inventory, manifests):
    current = sorted(p for p in case_root.rglob("*") if p.suffix in {".sql", ".test"})
    require({str(p.relative_to(case_root)) for p in current} == set(inventory), "inventory changed")
    for name, item in inventory.items():
        path = case_root / name
        result = path.with_suffix(".result")
        require(sha256(path.read_bytes()) == item["case_sha256"], f"case hash changed: {name}")
        require(result.is_file() and sha256(result.read_bytes()) == item["result_sha256"],
                f"result hash changed: {name}")
    for manifest in manifests:
        scope = (case_root / manifest["scope"]).resolve()
        require(scope.is_relative_to(case_root), "scope outside case root")
        files = [scope] if scope.is_file() else sorted(
            p for p in scope.rglob("*") if p.suffix in {".sql", ".test"})
        require(len(files) == manifest["case_files"], f"scope count changed: {manifest['scope']}")
        require(aggregate_digest(case_root, files) == manifest["case_result_sha256"],
                f"scope hash changed: {manifest['scope']}")


def observation(phase, evidence, counts, infra, *, status=None, timed_out=False,
                upstream_skipped=False, seconds=None, unexecuted=False):
    return {
        "phase": phase,
        "evidence": evidence,
        "reported_status": status,
        "counts": report_counts(counts),
        "infrastructure_error": infra,
        "timed_out": timed_out,
        "upstream_skipped": upstream_skipped,
        "reported_unexecuted": unexecuted,
        "seconds": seconds,
    }


def build(evidence_root, artifact_root, mo_source):
    paths = {
        "inventory": "full-real/inventory.json",
        "first_files": "full-real/files-corrected.json",
        "first_domains": "full-real/domains.json",
        "first_mismatches": "full-real/first-mismatches.json",
        "first_summary": "full-real/summary-corrected.json",
        "isolated_selection": "isolated/selected.json",
        "isolated_records": "isolated/records.json",
        "long_summary": "select-for-update-300/summary.json",
        "long_mismatches": "select-for-update-300/first-mismatches.json",
    }
    data = {key: read_json(evidence_root / path) for key, path in paths.items()}
    source_hashes = {path: sha256((evidence_root / path).read_bytes()) for path in paths.values()}
    inventory = unique_index(data["inventory"], "file")
    first = unique_index(data["first_files"], "file")
    selected = unique_index(data["isolated_selection"], "file")
    isolated = unique_index(data["isolated_records"], "scope")
    domains = unique_index(data["first_domains"], "evidence")
    long_run = data["long_summary"]
    require(len(inventory) == 1009 and set(inventory) == set(first), "inventory mismatch")
    require(len(domains) == 72, "unexpected domain count")
    first_summary = data["first_summary"]
    require(dict(Counter(item["status"] for item in first.values())) == first_summary["file_status_counts"],
            "first status summary differs")
    require(sum(item["infrastructure_blocked"] for item in first.values()) ==
            first_summary["files_with_infrastructure_errors"], "first infrastructure summary differs")
    require({name for name, item in first.items() if item["infrastructure_blocked"]} ==
            set(first_summary["infra_files"]), "first infrastructure files differ")
    require(sum(bool(item["counts"]["abnormal"]) for item in first.values()) ==
            first_summary["abnormal_files"], "first abnormal summary differs")
    require(set(selected) == set(isolated) == {
        name for name, item in first.items() if item["counts"]["abnormal"]
    }, "isolation selection does not equal first-run abnormal files")
    require(all(item == first[name] for name, item in selected.items()), "selection changed")
    require(long_run["scope"] == LONG_CASE and not long_run["timed_out"], "invalid long retry")
    require(isolated[LONG_CASE]["timed_out"] and not isolated[LONG_CASE]["files"],
            "expected timeout is missing")
    manifests = [*domains.values(), *isolated.values(), long_run]
    signature_fields = (
        "mo_revision", "tester_revision", "binary_sha256", "tester_classes_and_jars_sha256",
        "tester_diff_sha256", "metadata_compared", "known_issue_blocks_ignored",
        "fixture_user", "driver_timezone", "socket_timeout_ms",
    )
    signature = {key: manifests[0][key] for key in signature_fields}
    require(signature["mo_revision"] == MO_REVISION, "unexpected MO revision")
    require(signature["metadata_compared"] and signature["known_issue_blocks_ignored"],
            "unexpected tester comparison policy")
    require(all(all(m[key] == signature[key] for key in signature_fields) for m in manifests),
            "evidence provenance differs across rounds")
    require(not any(m.get("result_parser_diagnostics") for m in manifests), "parser diagnostics")
    revision = subprocess.check_output(["git", "-C", str(mo_source), "rev-parse", "HEAD"], text=True).strip()
    require(revision == MO_REVISION, "MO checkout revision differs")
    case_root = (mo_source / "test/distributed/cases").resolve()
    verify_inputs(case_root, inventory, manifests)

    domain_files = {}
    for domain in domains.values():
        for entry in domain["files"]:
            name = file_name(entry["file"])
            require(name not in domain_files, f"duplicate first report: {name}")
            domain_files[name] = (domain, entry)
    require(set(domain_files) == set(first), "first reports differ from inventory")
    for name, item in first.items():
        require({k: item[k] for k in ("file", "case_sha256", "result_sha256")} == inventory[name],
                f"inventory metadata differs: {name}")
        domain, entry = domain_files[name]
        require(item["evidence"] == domain["evidence"] and
                report_counts(item["counts"]) == report_counts(entry), f"first report differs: {name}")

    first_mismatches = unique_index(
        [{**item, "name": file_name(item["file"])} for item in data["first_mismatches"]], "name")
    require(set(first_mismatches).issubset(first), "unknown first mismatch file")
    long_mismatches = data["long_mismatches"]
    require(len(long_mismatches) == 1 and file_name(long_mismatches[0]["file"]) == LONG_CASE,
            "invalid long retry mismatch")
    rows = []
    for name, original in sorted(first.items()):
        domain, _ = domain_files[name]
        history = [observation(
            "first", original["evidence"], original["counts"], original["infrastructure_blocked"],
            status=original["status"], timed_out=domain["timed_out"],
            upstream_skipped=original["status"] == "upstream_ignored",
        )]
        mismatch = first_mismatches.get(name)
        mismatch_artifact = paths["first_mismatches"]
        mismatch_hash = source_hashes[mismatch_artifact]
        if name in isolated:
            record = isolated[name]
            directory = artifact_root / record["evidence"]
            live_summary = read_json(directory / "summary.json")
            for key in ("mo_revision", "tester_revision", "binary_sha256", "scope",
                        "case_result_sha256", "timed_out", "files", "status", "summary"):
                require(live_summary.get(key) == record.get(key), f"isolated artifact changed: {name}")
            require(len(record["files"]) <= 1, f"unexpected isolated report count: {name}")
            entry = record["files"][0] if record["files"] else None
            require(entry is None or file_name(entry["file"]) == name, f"wrong isolated case: {name}")
            history.append(observation(
                "isolated", record["evidence"], entry,
                bool(record["infrastructure_errors"]), status=record["status"],
                timed_out=record["timed_out"], seconds=record["seconds"],
                unexecuted=bool(record["unexecuted_files"]),
            ))
            mismatch_path = directory / "first-mismatches.json"
            mismatch_data = read_json(mismatch_path)
            require(len(mismatch_data) <= 1 and all(file_name(x["file"]) == name for x in mismatch_data),
                    f"wrong isolated mismatch: {name}")
            mismatch = mismatch_data[0] if mismatch_data else None
            mismatch_artifact = f"target/mo-regression/{record['evidence']}/first-mismatches.json"
            mismatch_hash = sha256(mismatch_path.read_bytes())
        if name == LONG_CASE:
            require(len(long_run["files"]) == 1 and file_name(long_run["files"][0]["file"]) == name,
                    "wrong long retry report")
            history.append(observation(
                "long_retry", LONG_EVIDENCE, long_run["files"][0],
                bool(long_run["infrastructure_errors"]), status=long_run["status"],
                timed_out=long_run["timed_out"], seconds=long_run["seconds"],
                unexecuted=bool(long_run["unexecuted_files"]),
            ))
            mismatch = long_mismatches[0]
            mismatch_artifact = paths["long_mismatches"]
            mismatch_hash = source_hashes[mismatch_artifact]
        chosen = latest_observation(history)
        counts = chosen["counts"]
        rows.append({
            **inventory[name],
            "status": classify(chosen),
            "selected_phase": chosen["phase"],
            "selected_evidence": chosen["evidence"],
            "counts": counts,
            "has_failed_statements": bool(counts and counts["failed"]),
            "has_ignored_statements": bool(counts and counts["ignored"]),
            "has_abnormal_statements": bool(counts and counts["abnormal"]),
            "without_comparison": not counts or counts["success"] + counts["failed"] == 0,
            "infrastructure_error": chosen["infrastructure_error"],
            "first_mismatch": summarize_mismatch(mismatch, mismatch_artifact, mismatch_hash),
            "observations": history,
        })

    status_counts = Counter(row["status"] for row in rows)
    signals = Counter(row["first_mismatch"]["signal"] for row in rows
                      if row["status"] == "failed" and row["first_mismatch"])
    first_connection = sum(item["actual"].strip() ==
                           "The mo-tester can not get valid connection to mo"
                           for item in first_mismatches.values())
    return {
        "schema_version": 1,
        "scope": "1009 original MO case files; one selected observation per file",
        "baseline_commit": BASELINE,
        "provenance": signature,
        "source_sha256": source_hashes,
        "status_precedence": ["infrastructure_error", "upstream_ignored", "unexecuted",
                              "abnormal", "failed", "passed_with_upstream_ignored", "passed"],
        "classification_note": "passed excludes ignored statements; counts can overlap across flags; "
                               "first mismatch signals are not proven independent defects",
        "summary": {
            "files": len(rows),
            "status_counts": {status: status_counts[status] for status in STATUSES},
            "files_with_failed_statements": sum(row["has_failed_statements"] for row in rows),
            "files_with_ignored_statements": sum(row["has_ignored_statements"] for row in rows),
            "files_with_abnormal_statements": sum(row["has_abnormal_statements"] for row in rows),
            "files_without_comparison": sum(row["without_comparison"] for row in rows),
            "files_with_infrastructure_error": sum(row["infrastructure_error"] for row in rows),
            "first_abnormal_files_selected_for_isolation": len(selected),
            "first_connection_mismatches": first_connection,
            "failed_files_by_first_mismatch_signal": dict(sorted(signals.items())),
        },
        "files": rows,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence-root", type=Path, required=True)
    parser.add_argument("--artifact-root", type=Path, required=True)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    ledger = build(args.evidence_root.resolve(), args.artifact_root.resolve(), args.mo_source.resolve())
    args.output.write_text(json.dumps(ledger, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(ledger["summary"], ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
