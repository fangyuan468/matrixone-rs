import copy
import json
from pathlib import Path
import unittest
import zlib

from w4_join_evidence import JoinEvidenceError, reduce_join_evidence

QUERY = "12345678-1234-4234-8234-123456789abc"


def frame(body):
    body = body.encode()
    return body + f" crc32={zlib.crc32(body):08x}\n".encode()


def stream(events, terminal="sql_status=ok", query=QUERY):
    data = b"unrelated stderr\n"
    for seq, event in enumerate(events, 1):
        data += frame("mors_join_event " + json.dumps(event, separators=(",", ":")) + f" event_seq={seq}")
    return data + frame(f"mors_join query_id={query} role=terminal {terminal} event_seq={len(events)+1} evidence_status=complete dropped=0")


def base(route, node, invocation, **fields):
    return dict(event="join", statement_id=QUERY, route=route, node=node,
                invocation=invocation, **fields)


def vector(node="J1", invocation=1, attempt=1, **changes):
    fields = dict(attempt=attempt, status="complete", build="left_source", probe="right_source",
                  key_parts=1, key_slots=[[0, 1]], build_instances=[dict(name="left_source", instance=0)],
                  probe_instances=[dict(name="right_source", instance=1)], build_input_rows=10,
                  build_null_keys=1, probe_input_rows=20, probe_null_keys=0, candidate_pairs=12,
                  output_rows=11, delivered_rows=10, downstream_success_rows=10, spill_read_bytes=0,
                  spill_write_bytes=0, build_retained_rows=9, build_encoded_bytes=144,
                  ht_allocated_bytes=256, ht_peak_bytes=384, budget_peak_bytes=999)
    fields.update(changes)
    return base("vector", node, invocation, **fields)


def legacy(**changes):
    fields = dict(record_type="invocation", attempt=None, status="complete", parent_invocation=None,
                  parent_build_attempt=None, left=["a"], right=["b"], active_build_attempt=2,
                  partition_count=2, path="row_spill", output_stage="emit_final_batch",
                  delivered_rows=100, downstream_success_rows=100, spill_read_frame_bytes=5000,
                  spill_write_frame_bytes=5000)
    fields.update(changes)
    return base("legacy", [0, 2], 10, **fields)


def legacy_events():
    parent = legacy()
    common = dict(event="join", statement_id=QUERY, route="legacy", node=[0, 2], invocation=10)
    attempts = [dict(common, record_type="build_attempt", attempt=i, active_build_attempt=i,
                     status="budget_stop" if i == 1 else "build_complete", build_side=side,
                     build_input_rows=10) for i, side in [(1, "left"), (2, "right")]]
    partitions = [dict(common, record_type="join_partition", active_build_attempt=2, partition=i,
                       status="complete", build_side="left", left_frame_bytes=1250, right_frame_bytes=1250)
                  for i in range(2)]
    io = dict(common, record_type="spill_io", active_build_attempt=2, complete_frame_bytes=5000)
    life = dict(common, record_type="allocation_lifecycle", active_build_attempt=2, partition=0,
                allocation_owner="legacy_hash", clock="CLOCK_MONOTONIC", outcome="released_after_complete",
                start_ns=1, complete_ns=2, release_ns=3, pid=5, os_tid=6)
    return attempts + partitions + [io, life, parent]


class JoinEvidenceTests(unittest.TestCase):
    def reject(self, raw, route="vector"):
        with self.assertRaises(JoinEvidenceError):
            reduce_join_evidence(raw, QUERY, route)

    def test_captured_sql_events_with_resource_and_derived_carrier(self):
        raw = (Path(__file__).with_name('fixtures') / 'w4_join_actual.txt').read_bytes()
        legacy = 'fbbdbb53-1749-4cc4-8a08-fe1cebd69d02'
        vector_id = '08f540ed-ef5a-4902-83dd-368675f0a806'
        stamped = b''.join(b'2026-12-03T22:19:00.123456789Z ' + line for line in raw.splitlines(keepends=True))
        old = reduce_join_evidence(stamped, legacy, 'legacy')
        new = reduce_join_evidence(stamped, vector_id, 'vector')
        self.assertEqual(len(old['joins']), 5)
        self.assertEqual(old['carriers'][0]['record_type'], 'derived_group_carrier')
        self.assertEqual(len(new['joins']), 5)
        self.assertEqual(new['resources'][0]['query_budget_used_bytes'], 0)
        lines = raw.splitlines(keepends=True)
        index = next(i for i, line in enumerate(lines) if b'"record_type":"resources"' in line)
        body = lines[index].rsplit(b' crc32=', 1)[0].replace(b'"query_budget_used_bytes":0', b'"query_budget_used_bytes":1')
        lines[index] = body + f' crc32={zlib.crc32(body):08x}\n'.encode()
        with self.assertRaises(JoinEvidenceError):
            reduce_join_evidence(b''.join(lines), vector_id, 'vector')

    def test_five_vector_nodes_and_abandoned_attempt(self):
        events = [vector(f"J{i}", i) for i in range(1, 6)]
        events.insert(3, vector("J4", 4, 1, status="abandoned"))
        events[4]["attempt"] = 2
        result = reduce_join_evidence(stream(events), QUERY, "vector")
        self.assertEqual({r["node"] for r in result["joins"]}, {"J1", "J2", "J3", "J4", "J5"})
        self.assertEqual(len(result["joins"]), 6)
        self.assertEqual(result["joins"][0]["ht_capacity_accounting"], "operator_buffer_capacity_not_allocator")
        self.assertEqual(result["p1_gate"], "not_evaluated")
        self.assertTrue(result["gaps"])

    def test_retry_partition_and_final_batch_are_separate(self):
        result = reduce_join_evidence(stream(legacy_events()), QUERY, "legacy")
        self.assertEqual([e["attempt"] for e in result["build_attempts"]], [1, 2])
        self.assertEqual(len(result["partitions"]), 2)
        self.assertEqual(result["joins"][0]["output_stage"], "emit_final_batch")
        self.assertEqual(result["joins"][0]["delivered_rows"], 100)
        self.assertEqual(result["spill_io"][0]["complete_frame_bytes"], 5000)
        self.assertNotIn("total_rows", result)
        events = legacy_events()
        events[4]["active_build_attempt"] = 1
        self.assertEqual(reduce_join_evidence(stream(events), QUERY, "legacy")["spill_io"][0]["active_build_attempt"], 1)
        events[4]["active_build_attempt"] = 3
        self.reject(stream(events), "legacy")

    def test_primary_lookup_null_and_proxy(self):
        event = legacy(path="primary_lookup", active_build_attempt=None, ht_peak_bytes=None,
                       ht_unavailable_reason="primary_lookup", lookup_budget_proxy_bytes=200)
        del event["partition_count"]
        result = reduce_join_evidence(stream([event]), QUERY, "legacy")["joins"][0]
        self.assertIsNone(result["retained_state_bytes"])
        self.assertEqual(result["ht_capacity_accounting"], "not_applicable:primary_lookup")
        self.assertIn("not independently observed", result["retained_state_gap"])

    def test_missing_capacity_is_gap_not_budget(self):
        e = vector()
        del e["ht_peak_bytes"]
        result = reduce_join_evidence(stream([e]), QUERY, "vector")["joins"][0]
        self.assertIn("ht_peak_gap", result)
        self.assertEqual(result["budget_peak_bytes"], 999)
        self.assertNotIn("ht_peak_bytes", result)

    def test_transport_rejections(self):
        good = stream([vector(), vector("J2", 2)])
        lines = good.splitlines(keepends=True)
        for bad in (b"".join(lines[:2] + lines[3:]), good[:-1], good.replace(b'"J1"', b'"K1"'),
                    b"".join(lines[:2] + [lines[1]] + lines[2:]), stream([vector()], terminal="sql_status=error"),
                    stream([vector()]).replace(b"dropped=0", b"dropped=1"), b"".join(lines[:-1])):
            self.reject(bad)
        self.reject(stream([vector()]).replace(b"dropped=0", b"dropped=1"))
        self.reject(stream([vector()], terminal="sql_status=ok sql_status=ok"))
        payload = f"mors_join query_id={QUERY} role=terminal sql_status=ok event_seq=2 evidence_status=complete dropped=1"
        self.reject(stream([vector()]).splitlines(keepends=True)[1] + frame(payload))
        self.reject(stream([vector()]).replace(b" evidence_status=complete", b" evidence_status=complete")[:-1])
        self.reject(stream([vector()]) + stream([vector()]))
        bad = frame('mors_join_event {"statement_id":"' + QUERY + '","event":"join","event":"join"} event_seq=1')
        self.reject(bad + frame(f"mors_join query_id={QUERY} role=terminal sql_status=ok event_seq=2 evidence_status=complete dropped=0"))
        nested = json.dumps(vector()).replace('"instance": 0', '"instance": 0, "instance": 1')
        self.reject(frame(f"mors_join_event {nested} event_seq=1") + frame(payload))

    def test_missing_fields_types_and_wrong_owner(self):
        for field, value in [("key_slots", None), ("build_input_rows", True), ("build_instances", []),
                             ("route", "legacy"), ("statement_id", "another"), ("record_type", [])]:
            e = vector()
            e[field] = value
            self.reject(stream([e]))
        e = vector()
        del e["candidate_pairs"]
        self.reject(stream([e]))
        e = vector()
        e["key_slots"] = [[0, False]]
        self.reject(stream([e]))

    def test_partition_and_attempt_counterexamples(self):
        original = legacy_events()
        variants = []
        variants.append([e for e in original if e.get("partition") != 1])
        duplicate = copy.deepcopy(original)
        duplicate.insert(3, copy.deepcopy(duplicate[2]))
        variants.append(duplicate)
        for change in (("node", [1, 3]), ("invocation", 11), ("active_build_attempt", 1),
                       ("left_frame_bytes", None)):
            bad = copy.deepcopy(original)
            bad[2][change[0]] = change[1]
            variants.append(bad)
        variants.append(original[1:])
        bad = copy.deepcopy(original)
        bad[5]["allocation_owner"] = "typed_hash"
        variants.append(bad)
        for events in variants:
            self.reject(stream(events), "legacy")

    def test_retry_carrier_and_child_delivery(self):
        carrier = base("legacy", None, 99, record_type="join_group_carrier", attempt=1,
                       status="complete", carrier="batch", retry_from=10, retry_to=20)
        batch = legacy(path="primary_lookup", active_build_attempt=None, ht_peak_bytes=None,
                       ht_unavailable_reason="primary_lookup", retry_edge=99, carrier="batch",
                       carrier_delivery_accounting="provisional_batch", delivery_accounting="delegated_to_retry")
        del batch["partition_count"]
        child = copy.deepcopy(batch)
        child.update(invocation=11, parent_invocation=10, primary_retry=True, retry_from=10,
                     carrier_delivery_accounting="provisional_batch", delivery_accounting="provisional_batch")
        row = copy.deepcopy(batch)
        row.update(invocation=20, carrier="row", carrier_delivery_accounting="retry_result",
                   delivery_accounting="retry_result")
        data = [carrier, batch, child, row]
        reduced = reduce_join_evidence(stream(data), QUERY, "legacy")
        self.assertEqual([e["delivery_scope"] for e in reduced["joins"]],
                         ["delegated_do_not_add", "provisional_not_production", "retry_delivery_boundary"])
        child["retry_from"] = 20
        self.reject(stream(data), "legacy")

    def test_unrelated_uuid_interleaved(self):
        first = stream([vector()]).splitlines(keepends=True)
        other = vector()
        other["statement_id"] = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
        first.insert(2, frame("mors_join_event " + json.dumps(other) + " event_seq=1"))
        self.assertEqual(len(reduce_join_evidence(b"".join(first), QUERY, "vector")["joins"]), 1)


if __name__ == "__main__":
    unittest.main()
