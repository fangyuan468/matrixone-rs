"""Reduce one F2 JOIN byte stream; never treat diagnostic evidence as a P1 gate."""
import json
import re
import uuid
import zlib


class JoinEvidenceError(ValueError):
    """The transport or ownership evidence is incomplete or inconsistent."""


def _fail(message):
    raise JoinEvidenceError(message)


def _pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            _fail(f"duplicate JSON field: {key}")
        result[key] = value
    return result


def _uint(value, name, *, zero=True):
    if type(value) is not int or value < (0 if zero else 1) or value > 2**64 - 1:
        _fail(f"invalid {name}")
    return value


def _text(value, name):
    if not isinstance(value, str) or not value:
        _fail(f"invalid {name}")
    return value


def _node(event):
    node = event.get("node")
    if event["route"] == "vector":
        return _text(node, "vector node")
    if not (isinstance(node, list) and len(node) == 2
            and all(type(v) is int and 0 <= v <= 2**64 - 1 for v in node)
            and node[0] < node[1]):
        _fail("invalid legacy node")
    return tuple(node)


def _identity(event):
    return event["route"], _node(event), event["invocation"]


def _parse(raw, query_id):
    if not isinstance(raw, bytes):
        _fail("raw input must be bytes")
    if raw and not raw.endswith(b"\n"):
        _fail("truncated raw stream")
    try:
        if str(uuid.UUID(query_id)) != query_id:
            _fail("query UUID must be canonical")
    except (TypeError, ValueError, AttributeError):
        _fail("query UUID must be canonical")
    events, terminal, seq = [], None, 0
    for line in raw.splitlines(keepends=True):
        line = re.sub(rb"^\d{4}-\d\d-\d\dT[\d:.]+Z ", b"", line, count=1)
        if not line.startswith(b"mors_join"):
            continue
        if not line.endswith(b"\n"):
            _fail("truncated JOIN frame")
        payload, sep, crc = line[:-1].rpartition(b" crc32=")
        if not sep or not re.fullmatch(rb"[0-9a-f]{8}", crc) or zlib.crc32(payload) != int(crc, 16):
            _fail("invalid JOIN frame CRC")
        body, sep, tail = payload.rpartition(b" event_seq=")
        if not sep:
            _fail("missing event_seq")
        try:
            tail = tail.decode("ascii")
            if body.startswith(b"mors_join_event "):
                if not re.fullmatch(r"[1-9][0-9]*", tail):
                    _fail("invalid event sequence")
                event = json.loads(body[len(b"mors_join_event "):], object_pairs_hook=_pairs,
                                   parse_constant=lambda _: _fail("invalid JSON number"))
                if not isinstance(event, dict):
                    _fail("event must be an object")
                owner = event.get("statement_id")
                _text(owner, "statement_id")
                fields = None
            elif body.startswith(b"mors_join "):
                parts = (body[len(b"mors_join "):].decode("ascii") + " event_seq=" + tail).split(" ")
                fields = {}
                for part in parts:
                    key, equal, value = part.partition("=")
                    if not equal or not key or not value or key in fields:
                        _fail("invalid or duplicate terminal field")
                    fields[key] = value
                owner = fields.get("query_id")
                _text(owner, "query_id")
                event = None
            else:
                _fail("invalid JOIN prefix")
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise JoinEvidenceError("invalid JOIN frame encoding or JSON") from exc
        if owner != query_id:
            continue
        number = tail.split(" ", 1)[0]
        if not re.fullmatch(r"[1-9][0-9]*", number) or int(number) != seq + 1:
            _fail("JOIN event sequence discontinuous or duplicate")
        seq += 1
        if terminal is not None:
            _fail("JOIN frame after terminal")
        if fields is not None:
            if (fields.get("role") != "terminal" or fields.get("sql_status") != "ok"
                    or fields.get("evidence_status") != "complete" or fields.get("dropped") != "0"):
                _fail("JOIN terminal is not complete and successful")
            terminal = fields
        else:
            if "_event_seq" in event or "event_seq" in event:
                _fail("reserved event field")
            event["_event_seq"] = seq
            events.append(event)
    if terminal is None or not events:
        _fail("missing JOIN event or terminal")
    return events, terminal


def _validate_event(e, route):
    if e.get("event") != "join" or e.get("route") != route:
        _fail("invalid event or wrong route")
    _uint(e.get("invocation"), "invocation", zero=False)
    kind = e.get("record_type", "vector_join" if route == "vector" else None)
    if not isinstance(kind, str):
        _fail("invalid record_type")
    if kind not in {"vector_join", "invocation", "build_attempt", "join_partition",
                    "spill_io", "allocation_lifecycle", "source_execution", "join_group_carrier",
                    "derived_group_carrier", "resources"}:
        _fail("unknown record_type")
    if kind == "vector_join" and route != "vector" or kind in {
        "invocation", "build_attempt", "join_partition", "spill_io", "source_execution",
        "join_group_carrier", "derived_group_carrier"} and route != "legacy" or kind == "resources" and route != "vector":
        _fail("wrong record owner route")
    if kind in ("join_group_carrier", "derived_group_carrier"):
        if e.get("node") is not None:
            _fail("invalid carrier node")
    else:
        _node(e)
    for name, value in e.items():
        if (name.endswith(("_rows", "_bytes", "_count", "_frames", "_elements", "_ns"))
                or name in {"attempt", "active_build_attempt", "parent_invocation", "parent_build_attempt",
                            "retry_edge", "carrier_attempt", "partition", "pid", "os_tid", "complete_os_tid", "release_os_tid"}):
            if value is not None:
                _uint(value, name)
    if kind != "spill_io" and kind != "allocation_lifecycle":
        _text(e.get("status"), "status")
        if e["status"] == "interrupted":
            _fail("unfinished JOIN record")
    for name in ("primary_retry", "guard_complete"):
        if name in e and type(e[name]) is not bool:
            _fail(f"invalid {name}")
    if kind == "vector_join":
        _uint(e.get("attempt"), "attempt", zero=False)
        for name in ("build", "probe"):
            _text(e.get(name), name)
        _uint(e.get("key_parts"), "key_parts", zero=False)
        slots = e.get("key_slots")
        if (not isinstance(slots, list) or len(slots) != e["key_parts"] or any(
                not isinstance(pair, list) or len(pair) != 2 or any(type(n) is not int or n < 0 for n in pair)
                for pair in slots)):
            _fail("invalid key_slots")
        for name in ("build_input_rows", "build_null_keys", "probe_input_rows", "probe_null_keys",
                     "candidate_pairs", "output_rows", "delivered_rows", "downstream_success_rows",
                     "spill_read_bytes", "spill_write_bytes"):
            _uint(e.get(name), name)
        for name in ("build_instances", "probe_instances"):
            values = e.get(name)
            if not isinstance(values, list) or not values:
                _fail(f"missing {name}")
            for item in values:
                if not isinstance(item, dict) or not isinstance(item.get("name"), str) or not item["name"]:
                    _fail(f"invalid {name}")
                _uint(item.get("instance"), "relation instance")
    elif kind == "invocation":
        if "parent_invocation" not in e or "parent_build_attempt" not in e or "attempt" not in e:
            _fail("missing invocation ownership")
        for name in ("left", "right"):
            if not isinstance(e.get(name), list) or not e[name] or any(not isinstance(v, str) or not v for v in e[name]):
                _fail(f"invalid {name}")
    elif kind == "build_attempt":
        _uint(e.get("attempt"), "attempt", zero=False)
        _uint(e.get("build_input_rows"), "build_input_rows")
        if e.get("build_side") not in ("left", "right"):
            _fail("invalid build side")
    elif kind == "join_partition":
        _uint(e.get("active_build_attempt"), "active_build_attempt", zero=False)
        _uint(e.get("partition"), "partition")
        for name in ("left_frame_bytes", "right_frame_bytes"):
            _uint(e.get(name), name)
        if e.get("build_side") not in ("left", "right"):
            _fail("invalid partition build side")
    elif kind == "allocation_lifecycle":
        if e.get("allocation_owner") not in ("typed_hash", "legacy_hash"):
            _fail("unknown allocation owner")
        if (route == "vector") != (e["allocation_owner"] == "typed_hash"):
            _fail("allocation owner route mismatch")
        if "partition" not in e:
            _fail("missing allocation partition")
        if e.get("clock") != "CLOCK_MONOTONIC" or e.get("outcome") not in (
                "released_after_complete", "discarded_before_complete"):
            _fail("invalid allocation lifecycle")
        for name in ("start_ns", "complete_ns", "release_ns", "pid", "os_tid"):
            if name not in e:
                _fail(f"missing lifecycle {name}")
    elif kind == "source_execution":
        for name in ("parent_invocation", "parent_build_attempt", "relation_instance", "alias", "role"):
            if name not in e:
                _fail(f"missing source {name}")
        _uint(e["parent_invocation"], "parent_invocation", zero=False)
        _uint(e["relation_instance"], "relation_instance")
        _text(e["alias"], "source alias")
        if e["role"] not in ("build", "probe_or_partition"):
            _fail("invalid source role")
    elif kind == "resources":
        if e.get("node") != "grouped_join" or e.get("attempt") != 0 or e.get("status") != "complete":
            _fail("invalid resource terminal")
        for name in ("query_budget_limit_bytes", "query_budget_used_bytes", "query_budget_peak_bytes", "parent_budget_used_bytes", "parent_lifetime_peak_bytes"):
            _uint(e.get(name), name)
        if e["query_budget_used_bytes"] != 0:
            _fail("query budget was not released")
    return kind


def reduce_join_evidence(raw: bytes, query_id: str, route: str) -> dict:
    """Validate complete F2 frames for query_id and return observations and gaps.

    route is the actual 'legacy' or 'vector' route, not an auto selector. Raises
    JoinEvidenceError on incomplete transport or contradictory ownership. All
    records remain separate; none of their inclusive counters are summed.
    """
    if route not in ("legacy", "vector"):
        _fail("route must be legacy or vector")
    events, terminal = _parse(raw, query_id)
    groups = {name: [] for name in ("vector_join", "invocation", "build_attempt", "join_partition",
                                     "spill_io", "allocation_lifecycle", "source_execution", "join_group_carrier",
                                     "derived_group_carrier", "resources")}
    for event in events:
        groups[_validate_event(event, route)].append(event)
    rows = groups["vector_join"] if route == "vector" else groups["invocation"]
    if not rows:
        _fail("no actual JOIN invocation")
    owners = {}
    for row in rows:
        key = _identity(row)
        attempt = row.get("attempt") if route == "vector" else None
        if (key, attempt) in owners:
            _fail("duplicate JOIN invocation/attempt")
        owners[key, attempt] = row
    by_id = {}
    for row in rows:
        by_id.setdefault(_identity(row), []).append(row)
    for key, versions in by_id.items():
        if route == "legacy" and len(versions) != 1:
            _fail("duplicate invocation")
        if route == "vector" and len({e["attempt"] for e in versions}) != len(versions):
            _fail("duplicate vector attempt")
    attempts, partitions = {}, {}
    for event in groups["build_attempt"]:
        key = _identity(event)
        if key not in by_id:
            _fail("orphan or wrong owner")
        ident = (key, event["attempt"])
        if ident in attempts:
            _fail("duplicate build attempt")
        attempts[ident] = event
    for event in groups["build_attempt"] + groups["join_partition"] + groups["spill_io"] + groups["allocation_lifecycle"]:
        key = _identity(event)
        if key not in by_id:
            _fail("orphan or wrong owner")
        parent = by_id[key][0]
        kind = event.get("record_type")
        if kind == "build_attempt":
            continue
        elif kind == "join_partition":
            active = event["active_build_attempt"]
            if parent.get("active_build_attempt") != active:
                _fail("partition build attempt owner mismatch")
            ident = (key, active, event["partition"])
            if ident in partitions:
                _fail("duplicate partition")
            partitions[ident] = event
        elif kind == "spill_io":
            active = event.get("active_build_attempt")
            if active is None or (key, active) not in attempts:
                _fail("spill I/O owner mismatch")
        elif kind == "allocation_lifecycle":
            if route == "vector" and (key, event.get("attempt")) not in owners:
                _fail("allocation attempt owner mismatch")
            if route == "legacy" and event.get("active_build_attempt") != parent.get("active_build_attempt"):
                _fail("allocation build attempt owner mismatch")
    for row in groups["invocation"]:
        key = _identity(row)
        if row.get("active_build_attempt") is not None:
            active = _uint(row["active_build_attempt"], "active_build_attempt", zero=False)
            if active > 2:
                _fail("unsupported active build attempt")
            if {attempt for (owner, attempt) in attempts if owner == key} != set(range(1, active + 1)):
                _fail("missing or extra build attempts")
        if row.get("path") in ("row_spill", "column_spill") or "partition_count" in row:
            count = _uint(row.get("partition_count"), "partition_count")
            found = [part for (owner, _, part) in partitions if owner == key]
            if len(found) != count or set(found) != set(range(count)):
                _fail("partition count or identity mismatch")
        elif any(owner == key for owner, _, _ in partitions):
            _fail("partition without parent partition_count")
    for e in groups["source_execution"] + groups["invocation"]:
        parent = e.get("parent_invocation")
        if parent is not None:
            matches = [key for key in by_id if key[0] == route and key[2] == parent]
            if len(matches) != 1:
                _fail("orphan or ambiguous parent invocation")
            parent_attempt = e.get("parent_build_attempt")
            if parent_attempt is not None and (matches[0], parent_attempt) not in attempts:
                _fail("orphan parent build attempt")
    carrier_by_id = {}
    for carrier in groups["join_group_carrier"] + groups["derived_group_carrier"]:
        ident = carrier["invocation"]
        if ident in carrier_by_id:
            _fail("duplicate carrier")
        carrier_by_id[ident] = carrier
    for row in groups["invocation"]:
        edge = row.get("retry_edge")
        if edge is not None and edge not in carrier_by_id:
            _fail("orphan carrier retry edge")
        if row.get("primary_retry") is True:
            if row.get("retry_from") != row.get("parent_invocation"):
                _fail("primary retry owner mismatch")
        if row.get("delivery_accounting") not in (None, "provisional_batch", "retry_result", "delegated_to_retry"):
            _fail("unknown delivery accounting")
    for carrier in groups["join_group_carrier"]:
        for name, accounting in (("retry_from", "provisional_batch"), ("retry_to", "retry_result")):
            ident = carrier.get(name)
            if ident is None:
                continue
            _uint(ident, name, zero=False)
            matching = [row for row in groups["invocation"]
                        if row["invocation"] == ident and row.get("retry_edge") == carrier["invocation"]]
            if len(matching) != 1 or matching[0].get("carrier_delivery_accounting") != accounting:
                _fail("carrier retry root mismatch")
    for carrier in groups["derived_group_carrier"]:
        for name in ("batch_root", "retry_from", "retry_to"):
            ident = carrier.get(name)
            if ident is not None:
                _uint(ident, name, zero=False)
                if not any(row["invocation"] == ident and row.get("retry_edge") == carrier["invocation"] for row in groups["invocation"]):
                    _fail("derived carrier root mismatch")
    if len(groups["resources"]) > 1:
        _fail("duplicate resource terminal")
    for lifecycle in groups["allocation_lifecycle"]:
        if lifecycle["partition"] is not None:
            key = _identity(lifecycle)
            if (key, lifecycle.get("active_build_attempt"), lifecycle["partition"]) not in partitions:
                _fail("allocation partition owner mismatch")
    gaps = [
        "six physical table leaves and six logical equality constraints require plan/scan evidence",
        "declared production budget, 2C4G, SQL/result SHA and route agreement require runner evidence",
        "independent allocator coverage and simultaneous HT peak require allocator observations",
        "build encoding, residual output, estimates, rescans and spill I/O require each emitted boundary to be present",
        "resource exhaustion, skew, cancellation, cleanup and paired performance require separate runs",
    ]
    result_rows = []
    for row in rows:
        measured = dict(row)
        measured["delivery_scope"] = {
            "provisional_batch": "provisional_not_production",
            "delegated_to_retry": "delegated_do_not_add",
            "retry_result": "retry_delivery_boundary",
        }.get(row.get("delivery_accounting"), "observed_node_boundary")
        measured["field_gaps"] = [name for name in (
            "left_input_rows", "right_input_rows", "estimated_rows", "build_input_rows",
            "build_retained_rows", "probe_input_rows", "candidate_pairs", "output_rows",
            "delivered_rows", "downstream_success_rows", "build_encoded_bytes")
            if row.get(name) is None]
        measured["ht_capacity_accounting"] = ("operator_buffer_capacity_not_allocator" if route == "vector"
                                               and row.get("ht_peak_bytes") is not None else "unavailable")
        if row.get("path") == "primary_lookup":
            if row.get("ht_unavailable_reason") != "primary_lookup" or row.get("ht_peak_bytes", "missing") is not None:
                _fail("invalid primary lookup HT reason")
            measured["ht_capacity_accounting"] = "not_applicable:primary_lookup"
            measured["retained_state_bytes"] = None
            measured["retained_state_gap"] = "lookup cache bytes not independently observed; budget proxy is not capacity"
        if row.get("ht_peak_bytes") is None and measured["ht_capacity_accounting"] != "not_applicable:primary_lookup":
            measured["ht_peak_gap"] = "actual HT capacity/peak not emitted"
        if row.get("build_budget_bytes") is None:
            measured["budget_gap"] = "declared per-node production budget not emitted"
        result_rows.append(measured)
    if route == "vector":
        actual_nodes = {e["node"] for e in rows if e["status"] == "complete"}
        if actual_nodes != {"J1", "J2", "J3", "J4", "J5"}:
            gaps.append("five completed Q9 JOIN nodes J1-J5 not established")
    else:
        gaps.append("five Q9 JOIN nodes and logical identity require plan correlation; legacy node ranges are not table identities")
    return {"query_id": query_id, "route": route, "terminal": terminal,
            "joins": result_rows, "build_attempts": groups["build_attempt"],
            "partitions": groups["join_partition"], "spill_io": groups["spill_io"],
            "allocations": groups["allocation_lifecycle"], "sources": groups["source_execution"],
            "carriers": groups["join_group_carrier"] + groups["derived_group_carrier"],
            "resources": groups["resources"], "gaps": gaps, "p1_gate": "not_evaluated"}
