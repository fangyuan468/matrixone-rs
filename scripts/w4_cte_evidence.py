"""Conservative reducer for checked F3 CTE diagnostic snapshots.

inspect() returns a diagnostic, not a Table 3 gate verdict. Unknown final-F3
fields and measurements must not be inferred from this snapshot.
"""
from __future__ import annotations

from collections import Counter
import re
import uuid
import zlib


class EvidenceError(ValueError):
    """Evidence is malformed, contradictory or incomplete."""


def number(event, key):
    value = event.get(key)
    if value is None or not re.fullmatch(r"0|[1-9][0-9]*", value):
        raise EvidenceError(f"invalid or missing {key}: {value!r}")
    return int(value)


def positive(event, key):
    value = number(event, key)
    if value == 0:
        raise EvidenceError(f"{key} must be positive")
    return value


def declaration_of(event):
    return f'{number(event, "cte_scope")}:{number(event, "cte_ordinal")}'


def read_frames(lines, query_id):
    """Verify the shared CTE/exec transport for one canonical query UUID."""
    try:
        canonical = str(uuid.UUID(query_id))
    except (ValueError, AttributeError) as exc:
        raise EvidenceError("invalid query UUID") from exc
    if canonical != query_id:
        raise EvidenceError("query ID must be a canonical UUID")
    frames = []
    for line in lines:
        line = re.sub(r"^\d{4}-\d\d-\d\dT[\d:.]+Z ", "", line, count=1)
        if not line.startswith(("mors_cte ", "mors_exec ")):
            continue
        if not re.search(r'(?:^| )query_id="?' + re.escape(query_id) + r'"?(?: |$)', line):
            continue
        if not line.endswith("\n"):
            raise EvidenceError("truncated CTE frame")
        body, sep, crc = line.rstrip("\n").rpartition(" crc32=")
        if not sep or not re.fullmatch(r"[0-9a-f]{8}", crc):
            raise EvidenceError("missing or malformed CRC")
        if f"{zlib.crc32(body.encode()):08x}" != crc:
            raise EvidenceError("CRC mismatch")
        kind, *items = body.split(" ")
        fields = {}
        for item in items:
            key, sep, value = item.partition("=")
            if not sep or not key or not value or key in fields:
                raise EvidenceError(f"invalid or duplicate field: {item}")
            fields[key] = value
        if fields.get("query_id", "").strip('"') != query_id:
            raise EvidenceError("query ID mismatch")
        if number(fields, "event_seq") != len(frames) + 1:
            raise EvidenceError("transport sequence is not continuous")
        frames.append((kind, fields))
    if not frames:
        raise EvidenceError("no frames for query")
    terminals = [i for i, (_, e) in enumerate(frames) if e.get("role") == "terminal"]
    if terminals != [len(frames) - 1] or frames[-1][0] != "mors_cte":
        raise EvidenceError("missing, repeated or non-final CTE transport terminal")
    end = frames[-1][1]
    if end.get("sql_status") != "ok" or end.get("evidence_status") != "complete" or number(end, "dropped") != 0:
        raise EvidenceError("SQL or transport failed")
    return [event for kind, event in frames[:-1] if kind == "mors_cte"]


def vector_intervals(event):
    """Intervals are producer-relative snapshot offsets, not actual cursor IDs."""
    intervals = {}
    for name in ("max", "join"):
        start = number(event, f"{name}_open_ns")
        end = number(event, f"{name}_close_ns")
        if end < start:
            raise EvidenceError(f"{name} close precedes open")
        first, last = event.get(f"{name}_first_ns"), event.get(f"{name}_last_ns")
        if (first == "none") != (last == "none"):
            raise EvidenceError(f"{name} first/last mismatch")
        if first != "none":
            first = number(event, f"{name}_first_ns")
            last = number(event, f"{name}_last_ns")
            if not start <= first <= last <= end:
                raise EvidenceError(f"{name} read offsets outside interval")
        intervals[name] = {"open_ns": start, "close_ns": end, "first_ns": first, "last_ns": last}
    lo = max(intervals["max"]["open_ns"], intervals["join"]["open_ns"])
    hi = min(intervals["max"]["close_ns"], intervals["join"]["close_ns"])
    return {"clock": "snapshot producer-relative monotonic offsets", "intervals": intervals,
            "overlap_ns": max(0, hi - lo), "overlap_interval_ns": [lo, hi] if hi > lo else None,
            "limitation": "aggregate reference slots, not independently identified consumer instances"}


def record_consumer_instance(instances, event, keys):
    instance = positive(event, "consumer_instance")
    if event["event"].endswith("_open"):
        if instance in instances:
            raise EvidenceError("duplicate consumer instance")
        instances[instance] = {"open": event}
        return
    pair = instances.get(instance)
    if not pair or "close" in pair or any(pair["open"].get(key) != event.get(key) for key in keys):
        raise EvidenceError("consumer instance or close identity mismatch")
    wall = number(event, "wall_ns")
    rows = number(event, "rows")
    if rows:
        if not number(event, "first_ns") <= number(event, "last_ns") <= wall:
            raise EvidenceError("consumer delivery offsets outside interval")
    elif (event.get("first_ns"), event.get("last_ns")) != ("none", "none"):
        raise EvidenceError("empty consumer contains delivery offsets")
    if event.get("cpu_ns") != "unavailable":
        number(event, "cpu_ns")
    pair["close"] = event


def inspect(lines, query_id, route, declaration):
    """Inspect one query; preserve other declarations to validate shared identities."""
    if route not in ("legacy", "vector") or not re.fullmatch(r"(?:0|[1-9][0-9]*):(?:0|[1-9][0-9]*)", declaration):
        raise EvidenceError("invalid route or declaration")
    events = read_frames(lines, query_id)
    scans, markers, producers, generations = {}, {}, {}, {}
    attempts, takeovers = {}, []
    consumers, opens, lookups, semantics, execution = [], [], [], [], []
    instances, stages = {}, {}
    reference_keys = ("cte_scope", "cte_ordinal", "ref_factor", "select_position", "source_index", "consumer")
    legacy_keys = (*reference_keys, "requested_ordered")
    cursor_keys = (*reference_keys, "producer_run", "memo_generation")
    tees, skips = set(), set()
    previous_time = -1
    for index, e in enumerate(events, 1):
        if e.get("route") != route or number(e, "seq") != index:
            raise EvidenceError("route or semantic sequence mismatch")
        now = number(e, "at_ns")
        if now < previous_time:
            raise EvidenceError("event time regressed")
        previous_time = now
        kind = e.get("event")
        if execution:
            raise EvidenceError("event after execution terminal")
        if not kind:
            raise EvidenceError("missing event")
        if kind == "producer_start":
            run = positive(e, "producer_run")
            cte = e.get("producer_cte")
            if route != "legacy" or run in producers or not cte or not re.fullmatch(r"[0-9]+:[0-9]+", cte):
                raise EvidenceError("duplicate or unbound producer")
            producers[run] = {"declaration": cte, "start": e}
        elif kind == "producer_terminal":
            run = positive(e, "producer_run")
            p = producers.get(run)
            if not p or "terminal" in p or e.get("producer_cte") != p["declaration"] or e.get("status") != "ok":
                raise EvidenceError("invalid producer terminal")
            if (any(s["start"]["producer_run"] == str(run) and "terminal" not in s for s in scans.values())
                    or any(a["start"]["producer_run"] == str(run) and "terminal" not in a for a in attempts.values())):
                raise EvidenceError("producer closed before physical scan or attempt")
            number(e, "wall_ns")
            p["terminal"] = e
        elif kind in ("parallel_attempt_start", "parallel_attempt_terminal"):
            scan_id, attempt, run = positive(e, "physical_scan_id"), positive(e, "attempt"), positive(e, "producer_run")
            key = (scan_id, attempt)
            p = producers.get(run)
            if route != "legacy" or not p or "terminal" in p or p["declaration"] != e.get("producer_cte"):
                raise EvidenceError("parallel attempt outside producer lifetime")
            if kind.endswith("start"):
                if key in attempts or scan_id in scans or positive(e, "workers") < 2:
                    raise EvidenceError("duplicate parallel attempt or invalid worker count")
                for field in ("tenant", "table", "read_seq", "catalog_root"):
                    number(e, field)
                previous = attempts.get((scan_id, attempt - 1))
                if attempt > 1 and (not previous or previous.get("terminal", {}).get("status") != "retry"
                                    or positive(e, "workers") >= positive(previous["start"], "workers")):
                    raise EvidenceError("retry has no preceding reduced-worker attempt")
                attempts[key] = {"start": e}
            else:
                item = attempts.get(key)
                if not item or "terminal" in item or any(item["start"].get(k) != e.get(k)
                    for k in ("producer_run", "producer_cte", "physical_scan_id", "attempt")):
                    raise EvidenceError("orphan or mismatched parallel terminal")
                if (e.get("status") not in ("ok", "retry", "fallback") or number(e, "published_rows") != 0
                        or (e.get("status") == "ok" and number(e, "error_code") != 0)):
                    raise EvidenceError("invalid parallel outcome or published partial rows")
                item["terminal"] = e
        elif kind == "parallel_hot_fallback":
            key = (positive(e, "parallel_scan_id"), positive(e, "attempt"))
            item = attempts.get(key)
            if (not item or item.get("terminal", {}).get("status") != "ok" or "hot_fallback" in item
                    or any(item["start"].get(k) != e.get(k) for k in ("producer_run", "producer_cte"))
                    or number(e, "error_code") == 0 or number(e, "published_rows") != 0):
                raise EvidenceError("unbound hot fallback")
            failed = [scan_id for scan_id, scan in scans.items() if scan.get("terminal", {}).get("status") == "error"
                      and scan["start"].get("scan_kind") == "hot_rows"
                      and scan["start"].get("producer_run") == e.get("producer_run")
                      and not scan.get("hot_fallback")]
            if len(failed) != 1:
                raise EvidenceError("hot fallback has no unambiguous failed physical scan")
            scans[failed[0]]["hot_fallback"] = key
            item["hot_scan_id"] = failed[0]
            item["hot_fallback"] = e
        elif kind == "parallel_sequential_takeover":
            key = (positive(e, "parallel_scan_id"), positive(e, "attempt"))
            item = attempts.get(key)
            physical = scans.get(positive(e, "physical_scan_id"))
            if (not item or (item.get("terminal", {}).get("status") != "fallback" and "hot_fallback" not in item) or not physical
                    or "terminal" in physical or any(item["start"].get(k) != e.get(k)
                    for k in ("producer_run", "producer_cte", "tenant", "table", "read_seq", "catalog_root"))
                    or any(physical["start"].get(k) != e.get(k) for k in ("producer_run", "producer_cte", "scan_kind"))
                    or key in takeovers):
                raise EvidenceError("unbound or duplicate sequential takeover")
            takeovers.append(key)
        elif kind in ("source_scan_start", "source_scan_terminal"):
            if route == "vector" and semantics:
                raise EvidenceError("scan after vector semantic terminal")
            scan_id, attempt, run = positive(e, "physical_scan_id"), positive(e, "attempt"), positive(e, "producer_run")
            # This snapshot has only attempt=1. A later retry contract must be checked anew.
            kinds = {"legacy": {"cold_batches", "hot_rows"}, "vector": {"morsel_stream"}}
            if attempt != 1 or e.get("scan_kind") not in kinds[route] or not re.fullmatch(r"[0-9]+:[0-9]+", e.get("producer_cte", "")):
                raise EvidenceError("unsupported attempt or unbound physical scan")
            if route == "legacy":
                p = producers.get(run)
                if not p or "terminal" in p or p["declaration"] != e["producer_cte"]:
                    raise EvidenceError("physical scan outside producer lifetime")
            if kind.endswith("start"):
                if scan_id in scans or any(key[0] == scan_id for key in attempts):
                    raise EvidenceError("duplicate physical scan ID")
                scans[scan_id] = {"start": e}
            else:
                if scan_id not in scans or "terminal" in scans[scan_id]:
                    raise EvidenceError("orphan or duplicate physical scan terminal")
                start = scans[scan_id]["start"]
                allowed_error = (route == "legacy" and e.get("scan_kind") == "hot_rows" and e.get("status") == "error"
                                 and any(item["start"].get("producer_run") == str(run)
                                         and item.get("terminal", {}).get("status") == "ok"
                                         and "hot_fallback" not in item for item in attempts.values()))
                if (any(start.get(k) != e.get(k) for k in ("producer_run", "producer_cte", "attempt", "scan_kind"))
                        or (e.get("status") not in ("ok", "ok_empty") and not allowed_error)):
                    raise EvidenceError("physical scan mismatch or failure")
                number(e, "rows")
                bases = {"cold_batches": "whole_batches_offered_to_callback",
                         "hot_rows": "rows_offered_to_callback",
                         "morsel_stream": "decoded_selected_rows_before_filter"}
                if e.get("rows_basis") != bases[e["scan_kind"]]:
                    raise EvidenceError("invalid row basis")
                scans[scan_id]["terminal"] = e
        elif kind in ("input_scan_start", "input_scan_terminal"):
            if semantics:
                raise EvidenceError("input marker after vector semantic terminal")
            marker_id, physical_id, run = e.get("input_scan_id"), positive(e, "physical_scan_id"), positive(e, "producer_run")
            if route != "vector" or not marker_id or marker_id == "none":
                raise EvidenceError("invalid input marker identity")
            if kind.endswith("start"):
                if marker_id in markers or any(m["physical_id"] == physical_id for m in markers.values()):
                    raise EvidenceError("duplicate input marker or physical association")
                scan = scans.get(physical_id)
                if not scan or "terminal" in scan or scan["start"]["producer_run"] != str(run):
                    raise EvidenceError("input marker outside physical scan")
                markers[marker_id] = {"physical_id": physical_id, "start": e}
            else:
                marker = markers.get(marker_id)
                scan = scans.get(physical_id)
                if not marker or marker["physical_id"] != physical_id or "terminal" in marker or not scan or "terminal" in scan or e.get("status") not in ("ok", "ok_empty"):
                    raise EvidenceError("invalid input marker terminal")
                if marker["start"]["producer_run"] != e.get("producer_run"):
                    raise EvidenceError("input marker producer mismatch")
                number(e, "rows")
                marker["terminal"] = e
        elif kind == "memo_install":
            generation, run = positive(e, "memo_generation"), positive(e, "producer_run")
            p = producers.get(run)
            if generation in generations or any(g["producer_run"] == run for g in generations.values()) or not p or "terminal" not in p or e.get("producer_cte") != p["declaration"]:
                raise EvidenceError("invalid memo installation")
            generations[generation] = {"producer_run": run, "declaration": p["declaration"], "live": True, "install": e}
        elif kind == "memo_evict":
            gen, run = positive(e, "memo_generation"), positive(e, "producer_run")
            item = generations.get(gen)
            if not item or not item["live"] or item["producer_run"] != run:
                raise EvidenceError("invalid memo eviction")
            item["live"] = False
            item["evict"] = e
        elif kind == "memo_lookup":
            declaration_of(e)
            if e.get("hit") not in ("true", "false"):
                raise EvidenceError("invalid memo lookup")
            if e["hit"] == "true":
                gen, run = positive(e, "memo_generation"), positive(e, "producer_run")
                item = generations.get(gen)
                if not item or not item["live"] or item["producer_run"] != run or item["declaration"] != e.get("producer_cte"):
                    raise EvidenceError("memo lookup references unavailable generation")
            elif any(e.get(k) != "none" for k in ("memo_generation", "producer_run", "producer_cte")):
                raise EvidenceError("miss unexpectedly has producer identity")
            lookups.append(e)
        elif kind == "consumer_open":
            declaration_of(e)
            for key in ("ref_factor", "source_index"):
                number(e, key)
            if not e.get("select_position") or not e.get("consumer") or e.get("requested_ordered") not in ("true", "false"):
                raise EvidenceError("invalid consumer reference")
            if "consumer_instance" in e:
                record_consumer_instance(instances, e, legacy_keys)
            opens.append(e)
        elif kind == "consumer_close":
            cte, run = declaration_of(e), positive(e, "producer_run")
            p = producers.get(run)
            if not p or "terminal" not in p or p["declaration"] != e.get("producer_cte") or e.get("status") not in ("ok", "ok_empty"):
                raise EvidenceError("invalid consumer producer or status")
            if e.get("mode") not in ("tee", "direct", "replay"):
                raise EvidenceError("unknown consumer mode")
            if e["mode"] != "replay" and p["declaration"] != cte:
                raise EvidenceError("direct consumer declaration differs from producer")
            gen = e.get("memo_generation")
            if gen != "none":
                item = generations.get(positive(e, "memo_generation"))
                if not item or item["producer_run"] != run or item["declaration"] != p["declaration"]:
                    raise EvidenceError("consumer references wrong generation")
            elif e["mode"] == "replay":
                raise EvidenceError("replay generation is unavailable")
            if e.get("measurement") != "materialized_return_consumption_unverified":
                number(e, "rows"); number(e, "row_size_bytes")
            elif e.get("rows") != "none" or e.get("row_size_bytes") != "none":
                raise EvidenceError("unobserved materialized consumption has measured rows")
            number(e, "wall_ns")
            if e.get("row_size_basis") != "join_estimate":
                raise EvidenceError("unknown consumer byte basis")
            if "consumer_instance" in e:
                if e.get("cpu_scope") != "execute_inclusive_producer_and_downstream" or e.get("variable_payload_basis") != "delivered_owned_variable_cells_excludes_fixed":
                    raise EvidenceError("unknown legacy consumer measurement basis")
                number(e, "variable_payload_bytes")
                record_consumer_instance(instances, e, legacy_keys)
            consumers.append(e)
        elif kind in ("consumer_cursor_open", "consumer_cursor_close"):
            if (route != "vector" or semantics or declaration_of(e) != declaration
                    or e.get("consumer") not in ("max", "join") or not e.get("select_position")):
                raise EvidenceError("invalid typed cursor identity")
            number(e, "ref_factor")
            number(e, "source_index")
            positive(e, "producer_run")
            positive(e, "memo_generation")
            if kind == "consumer_cursor_close":
                if (e.get("status") not in ("ok", "ok_empty")
                        or e.get("logical_slot_basis") != "fixed_width_including_null_excludes_validity"
                        or e.get("read_payload_bytes") != "unavailable"
                        or e.get("cpu_scope") != "thread_cursor_open_to_close_inclusive"):
                    raise EvidenceError("invalid typed cursor measurement basis")
                if (number(e, "rows") == 0) != (e["status"] == "ok_empty"):
                    raise EvidenceError("cursor row count contradicts status")
                number(e, "logical_slot_bytes")
            record_consumer_instance(instances, e, cursor_keys)
        elif kind == "stage_cpu":
            stage = e.get("stage")
            if route != "vector" or semantics or declaration_of(e) != declaration or stage in stages or e.get("status") != "ok":
                raise EvidenceError("invalid or duplicate typed CPU stage")
            positive(e, "producer_run")
            if stage == "scan_group" and e.get("cpu_scope") == "thread_inclusive_scan_decode_group_io_callbacks":
                counters = ("cpu_ns", "wall_ns")
            elif stage == "append_seal" and e.get("cpu_scope") == "append_calls_and_ready_transition":
                counters = ("append_cpu_ns", "append_wall_ns", "seal_cpu_ns", "seal_wall_ns")
            else:
                raise EvidenceError("unknown typed CPU stage or scope")
            for key in counters:
                if not key.endswith("cpu_ns") or e.get(key) != "unavailable":
                    number(e, key)
            stages[stage] = e
        elif kind == "terminal":
            if route != "vector" or semantics or declaration_of(e) != declaration or e.get("status") not in ("ok", "ok_empty"):
                raise EvidenceError("invalid semantic terminal")
            if number(e, "starts") != 1 or number(e, "completes") != 1:
                raise EvidenceError("vector producer did not complete exactly once")
            if positive(e, "producer_run") != 1 or positive(e, "memo_generation") != 1:
                raise EvidenceError("unexpected vector producer run or sealed generation")
            for key in ("scan_starts", "scan_rows", "appended_rows", "spool_rows", "payload_bytes", "capacity_bytes", "capacity_peak_bytes", "spool_budget_bytes", "append_wall_ns", "seal_wall_ns", "max_rows", "join_rows", "max_slot_bytes", "join_slot_bytes"):
                number(e, key)
            if e.get("slot_bytes_basis") != "logical_fixed_width_including_null_excludes_validity":
                raise EvidenceError("unknown vector slot byte basis")
            semantics.append(e)
        elif kind == "execution_terminal":
            if (route != "vector" or not semantics or execution or declaration_of(e) != declaration
                    or e.get("status") != semantics[0]["status"] or number(e, "error_code") != 0):
                raise EvidenceError("invalid or failed execution terminal")
            execution.append(e)
        elif kind in ("tee_terminal", "memo_skip"):
            run = positive(e, "producer_run")
            if run not in producers or "terminal" not in producers[run]:
                raise EvidenceError(f"{kind} has no completed producer")
            seen = tees if kind == "tee_terminal" else skips
            if run in seen:
                raise EvidenceError(f"duplicate {kind}")
            seen.add(run)
            if kind == "tee_terminal" and e.get("status") != "ok":
                raise EvidenceError("tee failed")
        else:
            raise EvidenceError(f"unknown event {kind!r}")
    if any("terminal" not in item for item in attempts.values()):
        raise EvidenceError("missing parallel attempt terminal")
    if attempts:
        from w4_evidence import scan_events
        try:
            scan_frames = scan_events("".join(lines).encode(), query_id)
        except (ValueError, UnicodeError) as exc:
            raise EvidenceError("invalid scan transport for parallel attempts") from exc
        for (scan_id, attempt), item in attempts.items():
            matching = [e for e in scan_frames if e.get("scan") == str(scan_id) and e.get("attempt") == str(attempt)]
            terminal = [e for e in matching if e.get("role") == "attempt"]
            exits = [e for e in matching if e.get("role") == "worker_exit"]
            results = [e for e in matching if e.get("role") == "worker_result"]
            workers = positive(item["start"], "workers")
            blocks = [e for e in matching if "worker" in e and "block" in e]
            block_keys = [(number(e, "worker"), number(e, "block")) for e in blocks]
            result_keys = [(number(e, "worker_id"), number(e, "block_id")) for e in results]
            if (len(terminal) != 1 or terminal[0].get("status") != item["terminal"]["status"]
                    or number(terminal[0], "workers") != workers
                    or len(exits) != workers or {number(e, "worker_id") for e in exits} != set(range(workers))
                    or any(number(e, "worker_id") >= workers or e.get("phase") not in ("scan", "validate")
                           for e in results)
                    or Counter(block_keys) != Counter(result_keys)
                    or any(number(e, "event_seq") >= number(terminal[0], "event_seq") for e in exits)):
                raise EvidenceError("parallel workers or scan terminal do not reconcile")
            if (item["terminal"]["status"] == "retry" and (scan_id, attempt + 1) not in attempts):
                raise EvidenceError("retry has no subsequent observed attempt")
            for block in blocks:
                result = next(e for e in results if e["worker_id"] == block["worker"] and e["block_id"] == block["block"])
                worker_exit = next(e for e in exits if e["worker_id"] == block["worker"])
                if (not number(block, "event_seq") < number(result, "event_seq") < number(worker_exit, "event_seq")
                        or (block.get("status") == "error" and number(result, "error_code") == 0)):
                    raise EvidenceError("worker result or exit does not follow its block scan")
            if item["terminal"]["status"] == "ok" and any(number(e, "error_code") != 0 for e in results):
                raise EvidenceError("successful attempt contains failed worker")
            if (item["terminal"]["status"] in ("fallback", "retry")
                    and item["terminal"].get("phase") == "worker_or_validate"
                    and not any(number(e, "error_code") == number(item["terminal"], "error_code") != 0 for e in results)):
                raise EvidenceError("worker failure reason has no matching result")
            if (item["terminal"].get("phase") == "merge" and number(item["terminal"], "error_code") == 0):
                raise EvidenceError("merge failure has no error code")
            if "hot_fallback" in item:
                hot = [e for e in scan_frames if e.get("role") == "hot" and e.get("status") == "fallback"
                       and number(e, "event_seq") > number(terminal[0], "event_seq")]
                if len(hot) != 1:
                    raise EvidenceError("hot fallback has no unambiguous scan owner")
            if (item["terminal"]["status"] == "fallback" or "hot_fallback" in item) and (scan_id, attempt) not in takeovers:
                raise EvidenceError("fallback has no observed sequential takeover")
            item["worker_results"] = results
            item["worker_exits"] = exits
    if any("terminal" not in x for x in scans.values()) or any("terminal" not in x for x in markers.values()):
        raise EvidenceError("missing scan terminal")
    if any(scan["terminal"].get("status") == "error" and "hot_fallback" not in scan for scan in scans.values()):
        raise EvidenceError("failed physical scan has no hot fallback")
    if any("terminal" not in p for p in producers.values()):
        raise EvidenceError("missing producer terminal")
    if any("close" not in pair for pair in instances.values()):
        raise EvidenceError("missing consumer instance close")
    for marker in markers.values():
        scan = scans[marker["physical_id"]]
        if scan["terminal"]["rows"] != marker["terminal"]["rows"]:
            raise EvidenceError("input marker rows differ from physical scan")
    if route == "legacy":
        def counts(items):
            if any(any(key not in item for key in legacy_keys) for item in items):
                raise EvidenceError("consumer reference field missing")
            return Counter(tuple(item[key] for key in legacy_keys) for item in items)
        if counts(opens) != counts(consumers):
            raise EvidenceError("consumer open/close reference counts differ")
        if instances and len(instances) != len(opens):
            raise EvidenceError("consumer instance evidence is partial")
    intervals = None
    if route == "vector":
        if len(semantics) != 1 or len(execution) != 1:
            raise EvidenceError("missing vector semantic or execution terminal")
        e = semantics[0]
        if number(e, "scan_starts") != len(scans) or number(e, "scan_rows") != sum(number(s["terminal"], "rows") for s in scans.values()):
            raise EvidenceError("vector physical scan counts do not reconcile")
        for scan_id, scan in scans.items():
            if scan["start"]["producer_run"] != e["producer_run"] or scan["start"]["producer_cte"] != declaration:
                raise EvidenceError("scan belongs to another producer")
            if not any(m["physical_id"] == scan_id for m in markers.values()):
                raise EvidenceError("physical scan has no typed input marker")
        if len(scans) != 1 or e.get("input_scan_id") not in markers or e.get("physical_scan_id") != str(next(iter(scans))):
            raise EvidenceError("semantic terminal does not identify the physical scan")
        intervals = vector_intervals(e)
        if instances or stages:
            names = [pair["open"]["consumer"] for pair in instances.values()]
            if sorted(names) != ["join", "max"] or set(stages) != {"scan_group", "append_seal"}:
                raise EvidenceError("incomplete typed consumption or CPU stages")
            for pair in instances.values():
                close = pair["close"]
                prefix = close["consumer"]
                if any(close[key] != e[key] for key in ("producer_run", "memo_generation")) or any(
                    close[key] != e.get(f"{prefix}_{summary_key}")
                    for key, summary_key in (("ref_factor", "ref_factor"), ("select_position", "select_position"),
                                             ("source_index", "source_index"), ("rows", "rows"),
                                             ("logical_slot_bytes", "slot_bytes"))
                ):
                    raise EvidenceError("typed cursor disagrees with sealed producer summary")
            if any(stage["producer_run"] != e["producer_run"] for stage in stages.values()):
                raise EvidenceError("typed CPU stage belongs to another producer")
    elif not (any(p["declaration"] == declaration for p in producers.values())
              or any(c["mode"] == "replay" and declaration_of(c) == declaration for c in consumers)):
        raise EvidenceError("missing target legacy producer or consumer")
    gaps = ["actual delivered consumer bytes", "complete physical scan and retry coverage",
            "result SHA and measured query wall/CPU", "final F3 field contract"]
    if not instances:
        gaps += ["per-stage CPU", "consumer instance identity and actual cursor open/close association",
                 "snapshot timing describes reference/producer scopes, not proven per-instance clocks"]
    elif route == "legacy":
        gaps.append("legacy independent producer and consumer CPU")
    else:
        gaps.append("typed producer CPU outside measured stages")
    cursor_opens, cursor_closes = [], []
    if route == "vector":
        cursor_opens = [pair["open"] for pair in instances.values()]
        cursor_closes = sorted((pair["close"] for pair in instances.values()), key=lambda event: number(event, "seq"))
    return {"query_id": query_id, "route": route, "declaration": declaration,
            "producers": producers, "generations": generations,
            "physical_scans": [{"id": k, "attempt": 1, **v} for k, v in scans.items()],
            "parallel_attempts": list(attempts.values()), "takeovers": takeovers,
            "input_markers": list(markers.values()), "memo_lookups": lookups,
            "consumer_opens": opens, "consumer_closes": consumers,
            "cursor_opens": cursor_opens, "cursor_closes": cursor_closes,
            "consumer_instances": instances, "stage_cpu": stages,
            "vector_semantic_terminal": semantics[0] if semantics else None,
            "snapshot_intervals": intervals, "gaps": gaps, "complete": False}



def check_observed_counts(result, *, producer_starts, producer_completes, physical_scans):
    """Apply caller-supplied snapshot counts; this never establishes Table 3 completeness.

    Counts are scoped to the selected declaration. Unsupported physical/retry
    coverage remains a gap even when all three expectations match.
    """
    expected = (producer_starts, producer_completes, physical_scans)
    if any(type(value) is not int or value < 0 for value in expected):
        raise EvidenceError("count expectations must be nonnegative integers")
    cte = result["declaration"]
    if result["route"] == "vector":
        terminal = result["vector_semantic_terminal"]
        starts, completes = number(terminal, "starts"), number(terminal, "completes")
    else:
        selected = [p for p in result["producers"].values() if p["declaration"] == cte]
        starts = len(selected)
        completes = sum("terminal" in p for p in selected)
    scans = sum(s["start"]["producer_cte"] == cte for s in result["physical_scans"])
    if (starts, completes, scans) != expected:
        raise EvidenceError(f"observed counts {(starts, completes, scans)} != expected {expected}")


def require_complete(result):
    """The snapshot does not establish the Table 3 hard conditions."""
    raise EvidenceError("table 3 incomplete: " + "; ".join(result["gaps"]))
