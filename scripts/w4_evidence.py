#!/usr/bin/env python3
"""Validation primitives for W4 result and diagnostic evidence.

The JSON inputs are intentionally explicit. A query entry contains ``sql``,
``sql_sha256``, ``golden``, ``golden_sha256`` and ``order`` (``ordered`` or
``multiset``). Paths are relative to the manifest. A result contains the mysql
batch header followed by rows; the optional last_query_id result is removed.
Live fixtures additionally provide ``golden_normalized_sha256``, calculated
after removing that trailing result without changing row order.
"""
import hashlib
import json
import math
from pathlib import Path
import re
import zlib

QUERIES = tuple(f"q{i}" for i in range(1, 23))
TABLES = {f"{name}.tbl" for name in (
    "customer", "lineitem", "nation", "orders", "part", "partsupp", "region", "supplier")}
SHA = re.compile(r"[0-9a-f]{64}\Z")


def digest(path):
    hasher = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            hasher.update(block)
    return hasher.hexdigest()


def checked_file(root, entry, label):
    path = (root / entry["path"]).resolve()
    expected = entry["sha256"]
    if not isinstance(expected, str) or not SHA.fullmatch(expected):
        raise ValueError(f"{label}: missing or invalid SHA-256")
    if not path.is_file() or digest(path) != expected:
        raise ValueError(f"{label}: missing file or SHA-256 mismatch")
    return path


def result_bytes(raw, order):
    lines = raw.decode("utf-8").splitlines()
    if len(lines) >= 2 and lines[-2].strip() == "last_query_id()":
        lines = lines[:-2]
    if not lines:
        raise ValueError("missing result header")
    if order == "multiset":
        lines = lines[:1] + sorted(lines[1:])
    elif order != "ordered":
        raise ValueError(f"unknown result order: {order}")
    return ("\n".join(lines) + "\n").encode()


def scan_events(raw, query_id):
    """Read one statement's F1 stream from plain or timestamped service logs."""
    if not query_id:
        raise ValueError("missing scan query ID")
    identity = f"mors_scan query_id={query_id}".encode()
    events = []
    for line in raw.splitlines(keepends=True):
        prefix, _, _ = line.partition(b" ")
        if re.fullmatch(rb"\d{4}-\d\d-\d\dT[\d:.]+Z", prefix):
            line = line.removeprefix(prefix + b" ")
        if line != identity and not line.startswith((identity + b" ", identity + b"\n")):
            continue
        payload, _, checksum = line.removesuffix(b"\n").rpartition(b" crc32=")
        if (not line.endswith(b"\n") or not re.fullmatch(rb"[0-9a-f]{8}", checksum)
                or zlib.crc32(payload) != int(checksum, 16)):
            raise ValueError("truncated or invalid scan event CRC")
        fields = {}
        for item in payload.decode("ascii").split(" ")[1:]:
            key, sep, value = item.partition("=")
            if not sep or not key or not value or key in fields:
                raise ValueError("invalid or duplicate scan event field")
            fields[key] = value
        if fields.get("event_seq") != str(len(events) + 1):
            raise ValueError("scan event sequence is discontinuous")
        events.append(fields)

    summaries = [event for event in events if event.get("role") == "statement"]
    terminals = [event for event in events if event.get("role") == "terminal"]
    if len(summaries) != 1 or len(terminals) != 1 or events[-2:] != summaries + terminals:
        raise ValueError("missing or misplaced scan statement summary or terminal")
    summary, terminal = summaries[0], terminals[0]
    if terminal.get("evidence_status") != "complete" or terminal.get("dropped") != "0":
        raise ValueError("scan evidence was dropped or incomplete")
    candidate = summary.get("strict_cold_candidate")
    if candidate not in ("true", "false") or terminal.get("strict_cold_eligible") != candidate:
        raise ValueError("scan cold qualification disagrees with terminal")
    return events


def q6_scan_reduce(raw, query_id, expected_route):
    """Reduce one checked F1 stream; unavailable measurements stay unavailable.

    Counters are attributed to their emitting owner, never inferred from an
    aggregate worker or from the statement qualification flags.
    """
    events = scan_events(raw, query_id)
    summary = events[-2]
    if summary.get("sql_status") != "ok":
        raise ValueError("scan statement did not succeed")
    if expected_route not in ("legacy", "vector"):
        raise ValueError("unknown Q6 route")
    gaps = []
    values = {}
    limit = (1 << 64) - 1

    def total(name, rows, field, reason=None):
        if not rows:
            gaps.append(f"{name}: {reason or 'no owner event'}")
            values[name] = None
            return
        numbers = []
        for row in rows:
            value = row.get(field, "")
            if not re.fullmatch(r"0|[1-9][0-9]*", value) or int(value) >= limit:
                gaps.append(f"{name}: {field} missing, unavailable or invalid")
                values[name] = None
                return
            numbers.append(int(value))
        result = sum(numbers)
        if result >= limit:
            gaps.append(f"{name}: u64 sum overflow")
            values[name] = None
        else:
            values[name] = result

    details = events[:-2]
    if any(e.get("status") in ("error", "fallback", "retry") for e in details):
        gaps.append("attempt: failed, fallback or retried; totals are not a qualified scan")
    # The legacy coordinator event intentionally has no status.
    checked = [e for e in details if e.get("role") in ("sum_worker", "hot", "prepare", "projection_prepare")
               or ("worker" in e and "block" in e)
               or (e.get("role") == "coordinator" and e.get("route") == "vector")]
    if any(e.get("status") != "ok" for e in checked):
        gaps.append("owner: status missing or unsuccessful")
    if summary.get("failed_or_retried") != "0":
        gaps.append("attempt: statement reports failed or retried work")
    if summary.get("routes") != "1" or summary.get("completed") != "1":
        gaps.append("route: expected exactly one completed scan route")
    if summary.get("route_kind") != ("1" if expected_route == "legacy" else "2"):
        gaps.append("route: statement owner kind missing or mismatched")
    values["strict_cold_eligible"] = events[-1]["strict_cold_eligible"]
    total("statement_hot_payload_bytes", [summary], "hot_payload_bytes")
    total("statement_hot_delivered_rows", [summary], "hot_delivered_rows")
    workers = []
    if expected_route == "vector":
        storage = [e for e in details if e.get("route") == "vector" and e.get("role") == "storage"]
        coord = [e for e in details if e.get("route") == "vector" and e.get("role") == "coordinator"]
        workers = [e for e in details if e.get("route") == "vector" and e.get("role") == "sum_worker"]
        if (len(storage) != 1 or len(coord) != 1 or not re.fullmatch(r"[1-9][0-9]*", storage[0].get("scan", ""))
                or storage[0].get("scan") != coord[0].get("scan")):
            gaps.append("vector: expected one matching storage and coordinator owner")
            storage, coord = [], []
        if (any(e.get("scan") != coord[0].get("scan") for e in workers) if coord else bool(workers)):
            gaps.append("vector: SUM worker scan identity mismatch")
            workers = []
        if any(e.get("attempt") != "1" for e in storage + coord + workers):
            gaps.append("vector: missing or mismatched scan attempt")
        for name, field in (("cold_blocks", "cold_blocks"), ("cold_rows", "cold_rows"),
                            ("hot_rows", "hot_rows"), ("predicate_bytes", "predicate_bytes"),
                            ("projection_bytes", "projection_bytes"), ("visibility_bytes", "visibility_bytes"),
                            ("logical_projection_bytes", "logical_projection_bytes"),
                            ("decode_cpu_ns", "decode_cpu_ns"), ("decoded_bytes", "decoded_bytes"),
                            ("decoded_cache_requests", "decoded_cache_requests"),
                            ("decoded_cache_value_bytes", "decoded_cache_value_bytes"),
                            ("location_bytes", "location_bytes"),
                            ("repeated_read_bytes", "repeated_payload_bytes"),
                            ("cold_pruned_blocks", "pruned"),
                            ("invisible_blocks", "invisible_blocks"),
                            ("encoded_object_bytes", "object_bytes"), ("encoded_inline_bytes", "inline_bytes")):
            total(name, storage, field)
        for name, field in (("selected_rows", "selected_rows"), ("cold_scan_cpu_ns", "scan_cpu_ns"),
                            ("io_handoff_wall_ns", "io_handoff_wall_ns"),
                            ("object_payload_bytes", "object_payload_read_bytes"),
                            ("inline_payload_bytes", "inline_payload_read_bytes"),
                            ("hot_payload_bytes", "hot_payload_read_bytes"),
                            ("object_side_bytes", "object_side_bytes"),
                            ("directory_delivery_bytes", "directory_delivery_bytes"),
                            ("object_handle_hits", "object_handle_hits"), ("object_handle_misses", "object_handle_misses")):
            total(name, coord, field)
        total("sum_worker_cpu_ns", workers, "cpu_ns", "no SUM worker event")
        gaps.append("scan_worker_morsels: vector per-scanner morsels unavailable")
        gaps.append("cold_selected_rows/hot_selected_rows: vector coordinator emits only the combined count")
        if values.get("hot_rows") != 0:
            gaps.append("cold_decode_bytes: vector decoded bytes combine hot and cold")
            gaps.append("cold_logical_projection_bytes/hot_logical_projection_bytes: vector storage emits only the combined count")
    else:
        attempts = [e for e in details if e.get("route") == "legacy" and e.get("role") == "attempt"]
        coord = [e for e in details if e.get("route") == "legacy" and e.get("role") == "coordinator"]
        cold = [e for e in details if e.get("route") == "legacy" and "worker" in e and "block" in e]
        hot = [e for e in details if e.get("route") == "legacy" and e.get("role") == "hot"]
        if (len(attempts) != 1 or len(coord) != 1 or attempts[0].get("status") != "ok"
                or not re.fullmatch(r"[1-9][0-9]*", coord[0].get("scan", ""))
                or not re.fullmatch(r"[1-9][0-9]*", coord[0].get("attempt", ""))
                or any(e.get("scan") != coord[0].get("scan") or e.get("attempt") != coord[0].get("attempt") for e in cold + attempts)):
            gaps.append("legacy: missing, retried or mismatched attempt/coordinator")
            cold, coord = [], []
        if len({e.get("block") for e in cold}) != len(cold):
            gaps.append("legacy: duplicate block in one attempt")
            cold = []
        workers = cold
        for name, field in (("cold_blocks", "blocks"), ("cold_pruned_blocks", "pruned"),
                            ("cold_rows", "visible_rows"), ("cold_selected_rows", "selected_rows"),
                            ("predicate_bytes", "predicate_bytes"), ("projection_bytes", "projection_bytes"),
                            ("visibility_bytes", "visibility_bytes"), ("location_bytes", "location_bytes"),
                            ("cold_logical_projection_bytes", "logical_projection_bytes"),
                            ("decode_cpu_ns", "decode_cpu_ns"), ("decoded_bytes", "decoded_bytes"),
                            ("object_payload_bytes", "object_payload_read_bytes"),
                            ("inline_payload_bytes", "inline_payload_read_bytes"),
                            ("repeated_read_bytes", "repeated_payload_bytes"),
                            ("encoded_object_bytes", "object_bytes"), ("encoded_inline_bytes", "inline_bytes"),
                            ("object_side_bytes", "object_side_bytes"), ("directory_delivery_bytes", "directory_delivery_bytes"),
                            ("object_handle_hits", "object_handle_hits"), ("object_handle_misses", "object_handle_misses")):
            total(name, cold, field)
        total("worker_scan_cpu_ns", cold, "scan_cpu_ns")
        total("coordinator_scan_cpu_ns", coord, "scan_cpu_ns")
        worker_cpu = values["worker_scan_cpu_ns"]
        coordinator_cpu = values["coordinator_scan_cpu_ns"]
        if worker_cpu is not None and coordinator_cpu is not None:
            combined = worker_cpu + coordinator_cpu
            if combined < limit:
                # These are disjoint thread CPU spans in the same attempt.
                values["cold_scan_cpu_ns"] = combined
            else:
                gaps.append("cold_scan_cpu_ns: u64 sum overflow")
        total("prepare_scan_cpu_ns", [e for e in details if e.get("route") == "legacy" and e.get("role") == "prepare"], "scan_cpu_ns")
        total("projection_prepare_cpu_ns", [e for e in details if e.get("route") == "legacy" and e.get("role") == "projection_prepare"], "scan_cpu_ns")
        total("hot_rows", hot, "hot_rows")
        total("hot_payload_bytes", hot, "hot_bytes")
        total("hot_selected_rows", hot, "selected_rows")
        total("hot_logical_projection_bytes", hot, "logical_projection_bytes")
        total("hot_candidate_bytes", hot, "candidate_bytes")
        total("hot_delivery_bytes", hot, "delivery_bytes")
        total("hot_scan_cpu_ns", hot, "scan_cpu_ns")
        total("hot_inclusive_cpu_ns", hot, "hot_inclusive_cpu_ns")
        gaps.append("sum_worker_cpu_ns: legacy reducer CPU is subtracted but not emitted")
    object_bytes = values.get("object_payload_bytes")
    inline_bytes = values.get("inline_payload_bytes")
    if object_bytes is not None and inline_bytes is not None:
        if object_bytes + inline_bytes < limit:
            values["cold_observed_payload_bytes"] = object_bytes + inline_bytes
        else:
            gaps.append("cold_observed_payload_bytes: u64 sum overflow")
    scan_cpu = values.get("cold_scan_cpu_ns")
    decode_cpu = values.get("decode_cpu_ns")
    if values["strict_cold_eligible"] == "true":
        if values["statement_hot_payload_bytes"] != 0 or values["statement_hot_delivered_rows"] != 0:
            gaps.append("cold qualification requires explicit zero hot payload bytes and delivered rows")
            values["strict_cold_eligible"] = "false"
        if values.get("hot_rows") not in (0, None) or values.get("hot_payload_bytes") not in (0, None):
            gaps.append("cold qualification conflicts with hot owner counters")
            values["strict_cold_eligible"] = "false"
    if (scan_cpu and decode_cpu is not None and decode_cpu <= scan_cpu
            and (expected_route == "legacy" or values.get("hot_rows") == 0)):
        values["cold_attempt_decode_percent"] = 100 * decode_cpu / scan_cpu
    else:
        gaps.append("cold_attempt_decode_percent: scan/decode CPU unavailable, inconsistent or mixed with hot")
    counts = {}
    productive = {}
    for worker in workers:
        identity = worker.get("worker")
        if identity and (expected_route != "vector" or worker.get("morsels") == "1"):
            counts[identity] = counts.get(identity, 0) + 1
            if expected_route == "legacy" and worker.get("status") == "ok":
                fields = [worker.get(key, "") for key in
                          ("blocks", "pruned", "visible_rows", "selected_rows", "logical_projection_bytes", "delivered_batches")]
                if all(re.fullmatch(r"0|[1-9][0-9]*", value) and int(value) < limit for value in fields):
                    blocks, pruned, visible, selected, projected, delivered = map(int, fields)
                    if blocks > pruned and 0 < selected <= visible and projected > 0 and delivered > 0:
                        productive[identity] = productive.get(identity, 0) + 1
                else:
                    gaps.append("scan_worker_productive_morsels: missing or invalid block, row or projection evidence")
        else:
            gaps.append("worker_morsels: missing identity or unexpected morsel count")
    values["sum_worker_morsels" if expected_route == "vector" else "scan_worker_morsels"] = counts
    if expected_route == "legacy":
        values["scan_worker_productive_morsels"] = productive
    if len(productive) < 2:
        gaps.append("scan_worker_productive_morsels: fewer than two productive scan workers")
    encoded = [values.get(k) for k in ("predicate_bytes", "projection_bytes", "visibility_bytes")]
    sources = [values.get(k) for k in ("encoded_object_bytes", "encoded_inline_bytes")]
    if all(v is not None for v in encoded + sources) and sum(encoded) == sum(sources) and sum(encoded) < limit:
        values["cold_physical_bytes"] = sum(encoded)
        if values["strict_cold_eligible"] == "true" and values.get("hot_payload_bytes") == 0:
            values["physical_total_bytes"] = sum(encoded)
    else:
        gaps.append("physical_total_bytes: delivered encoded source/purpose accounting missing or inconsistent")
    cpu_parts = ([values.get(k) for k in ("cold_scan_cpu_ns", "prepare_scan_cpu_ns", "projection_prepare_cpu_ns", "hot_scan_cpu_ns")]
                 if expected_route == "legacy" else [values.get("cold_scan_cpu_ns")])
    if values["strict_cold_eligible"] == "true" and all(v is not None for v in cpu_parts) and sum(cpu_parts) < limit:
        values["total_scan_cpu_ns"] = sum(cpu_parts)
        if values.get("physical_total_bytes"):
            values["scan_ns_per_byte"] = sum(cpu_parts) / values["physical_total_bytes"]
    else:
        gaps.append("total_scan_cpu_ns: complete strictly cold scan CPU unavailable")
    for message in ("pure_wait_ns: I/O handoff wall includes work; pure wait unavailable",
                    "cycles: hardware cycles unavailable", "query_cpu_ns: no statement CPU event",
                    "query_wall_ns: no statement wall event", "profile_decode: independent profile required"):
        gaps.append(message)
    return {"values": values, "gaps": gaps, "passed": False}


def load_fixture(path):
    path = Path(path).resolve()
    data = json.loads(path.read_text())
    root = path.parent
    seed = data["seed"]
    if set(seed) != TABLES:
        raise ValueError("fixture must identify all eight SF1 seed files")
    for name, spec in seed.items():
        if Path(spec["path"]).name != name:
            raise ValueError(f"seed name mismatch: {name}")
        checked_file(root, spec, name)
    checked_file(root, data["ddl"], "DDL")
    queries = data["queries"]
    if set(queries) != set(QUERIES):
        raise ValueError("fixture must contain exactly q1 through q22")
    for name, entry in queries.items():
        checked_file(root, {"path": entry["sql"], "sha256": entry["sql_sha256"]}, name + " SQL")
        golden = checked_file(root, {"path": entry["golden"], "sha256": entry["golden_sha256"]}, name + " golden")
        contents = golden.read_bytes()
        result_bytes(contents, entry["order"])
        if "golden_normalized_sha256" in entry:
            actual = hashlib.sha256(result_bytes(contents, "ordered")).hexdigest()
            if actual != entry["golden_normalized_sha256"]:
                raise ValueError(f"{name}: normalized golden SHA-256 mismatch")
    return data


def validate_record(record, fixture, fixture_root, evidence_root, target_vector):
    problems = []
    if record.get("exit") != 0:
        problems.append("query exit missing or nonzero")
    query = record.get("query")
    if query not in fixture["queries"]:
        return ["unknown query"]
    spec = fixture["queries"][query]
    if record.get("sql_sha256") != spec["sql_sha256"]:
        problems.append("SQL SHA missing or mismatched")
    try:
        actual = (Path(evidence_root) / record["result"]).read_bytes()
        expected = (Path(fixture_root) / spec["golden"]).read_bytes()
    except (KeyError, OSError) as exc:
        return problems + [f"missing result: {exc}"]
    try:
        actual = result_bytes(actual, spec["order"])
        expected = result_bytes(expected, spec["order"])
        actual_sha = hashlib.sha256(actual).hexdigest()
        if record.get("result_sha256") != actual_sha:
            problems.append("result SHA missing or mismatched")
        if actual != expected:
            problems.append("result differs from frozen result")
    except (ValueError, UnicodeError) as exc:
        problems.append(str(exc))
    seconds = record.get("seconds")
    if not isinstance(seconds, (int, float)) or isinstance(seconds, bool) or not math.isfinite(seconds) or seconds < 0:
        problems.append("missing or invalid elapsed seconds")
    route = record.get("route")
    expected_route = ("vector" if query in target_vector and record.get("arm") == "B"
                      and record.get("round") != 0 else "legacy")
    if route != expected_route:
        problems.append(f"route missing or mismatched: expected {expected_route}")
    if not record.get("route_event"):
        problems.append("missing route event")
    if record.get("contamination_checked") is not True or record.get("foreign_events") != []:
        problems.append("exclusive window missing or contaminated")
    return problems


def make_gate_tables(records):
    """Do not infer F1/F2/F3 tables from absent or unadapted events."""
    return {"status": "failed", "tables": {}, "missing": [
        "F1 paired scan evidence and complete scan metrics",
        "F2 JOIN event adapter and paired node evidence",
        "F3 CTE event adapter and paired producer/consumer evidence",
        "999 Hz profile and symbol attribution",
        "P1 resource, semantic and regression gates",
    ], "record_count": len(records)}


def reduce_diagnostic_records(records, root):
    """Reduce checked raw files while retaining each source and all missing evidence."""
    from w4_cte_evidence import inspect
    from w4_join_evidence import reduce_join_evidence

    if not isinstance(records, list):
        raise ValueError("diagnostic records must be an array")
    tables = {name: [] for name in ("q6", "q9", "q15")}
    for record in records:
        if not isinstance(record, dict) or record.get("query") not in tables:
            raise ValueError("invalid diagnostic record")
        query, route, query_id = record["query"], record.get("route"), record.get("query_id")
        row = {key: record.get(key) for key in ("query", "route", "query_id", "raw", "round", "arm", "declaration")}
        try:
            if record.get("collection_error") or record.get("query_error") or record.get("duplicate_query_id"):
                raise ValueError("collection or query failed, or query identity was reused")
            if record.get("expected_route", route) != route:
                raise ValueError("observed route does not match scheduled route")
            path = checked_file(root, record["raw"], "raw diagnostic")
            raw = path.read_bytes()
            if query == "q6":
                result = q6_scan_reduce(raw, query_id, route)
            elif query == "q9":
                result = reduce_join_evidence(raw, query_id, route)
            else:
                result = inspect(raw.decode("utf-8").splitlines(keepends=True), query_id, route, record.get("declaration"))
            row.update(status="observed", observation=result, gaps=result.get("gaps", []))
        except (KeyError, OSError, TypeError, ValueError, UnicodeError) as exc:
            row.update(status="rejected", gaps=[str(exc)])
        tables[query].append(row)
    return {"status": "failed", "tables": tables, "missing": [
        "diagnostic observations do not establish paired P1 gates",
        "new dual cold-block scan evidence", "Q9 independent allocator evidence",
        "Q15 physical scan retry ledger", "frozen SF1, profile and resource/semantic gates"]}
