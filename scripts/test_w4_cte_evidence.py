import pathlib
import unittest
import zlib

from w4_cte_evidence import EvidenceError, check_observed_counts, inspect, require_complete

LOG = pathlib.Path(__file__).with_name('fixtures') / 'w4_cte_evidence.txt'
LEGACY = 'c58cf35c-b79e-4ef7-b261-853055a18919'
VECTOR = '06b8eb7b-0ae6-430c-968d-da08de3e97e7'
LEGACY_RESCAN = '720658af-355c-43df-83f7-9c578988cc27'
VECTOR_EMPTY = '3d27085d-0144-4424-a7fd-6449b1b07ade'


def frame(body):
    return f'{body} crc32={zlib.crc32(body.encode()):08x}\n'


def mutate(line, old, new):
    body = line.rsplit(' crc32=', 1)[0]
    assert old in body
    return frame(body.replace(old, new, 1))


class EvidenceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.lines = LOG.read_text().splitlines(keepends=True)

    def selected(self, q):
        return [x for x in self.lines if x.startswith('mors_cte query_id=' + q + ' ')]

    def test_actual_legacy(self):
        result = inspect(self.lines, LEGACY, 'legacy', '0:0')
        self.assertEqual([s['terminal']['rows'] for s in result['physical_scans']], ['4', '0'])
        self.assertEqual([e['mode'] for e in result['consumer_closes']], ['tee', 'replay', 'replay'])
        self.assertEqual(sum(e['hit'] == 'true' for e in result['memo_lookups']), 2)
        with self.assertRaises(EvidenceError):
            require_complete(result)

    def test_parallel_attempt_real_frames_and_causal_rejections(self):
        for name, expected in (("w4_q15_parallel_success.txt", "ok"),
                               ("w4_q15_parallel_budget_fallback.txt", "fallback")):
            lines = LOG.with_name(name).read_text().splitlines(keepends=True)
            query = lines[0].split("query_id=", 1)[1].split()[0]
            result = inspect(lines, query, "legacy", "0:0")
            attempt = result["parallel_attempts"][0]
            self.assertEqual(attempt["terminal"]["status"], expected)
            self.assertEqual(len(attempt["worker_exits"]), 2)
            self.assertEqual(bool(result["takeovers"]), expected == "fallback")
            index = next(i for i, line in enumerate(lines) if "role=worker_exit" in line)
            broken = lines.copy()
            old = lines[index].split("worker_id=", 1)[1].split()[0]
            broken[index] = mutate(lines[index], "worker_id=" + old, "worker_id=99")
            with self.assertRaises(EvidenceError):
                inspect(broken, query, "legacy", "0:0")
            if expected == "fallback":
                index = next(i for i, line in enumerate(lines) if "event=parallel_sequential_takeover" in line)
                broken = lines.copy()
                old = lines[index].split("read_seq=", 1)[1].split()[0]
                broken[index] = mutate(lines[index], "read_seq=" + old, "read_seq=" + str(int(old) + 1))
                with self.assertRaises(EvidenceError):
                    inspect(broken, query, "legacy", "0:0")

    def test_controlled_hot_fallback_requires_failed_scan_and_takeover(self):
        lines = LOG.with_name("w4_q15_parallel_hot_fallback.txt").read_text().splitlines(keepends=True)
        query = "00000000-0000-4000-8000-000000000001"
        result = inspect(lines, query, "legacy", "0:0")
        self.assertEqual(result["parallel_attempts"][0]["terminal"]["status"], "ok")
        self.assertEqual(result["takeovers"], [(1, 1)])
        index = next(i for i, line in enumerate(lines) if "event=source_scan_terminal" in line and "status=error" in line)
        broken = lines.copy()
        broken[index] = mutate(lines[index], "status=error", "status=ok")
        with self.assertRaises(EvidenceError):
            inspect(broken, query, "legacy", "0:0")
        index = next(i for i, line in enumerate(lines) if "event=parallel_hot_fallback" in line)
        broken = lines.copy()
        broken[index] = mutate(lines[index], "published_rows=0", "published_rows=1")
        with self.assertRaises(EvidenceError):
            inspect(broken, query, "legacy", "0:0")

    def test_actual_vector(self):
        result = inspect(self.lines, VECTOR, 'vector', '0:0')
        self.assertEqual(len(result['physical_scans']), 1)
        self.assertEqual(len(result['input_markers']), 1)
        self.assertEqual(result['vector_semantic_terminal']['slot_bytes_basis'], 'logical_fixed_width_including_null_excludes_validity')
        with self.assertRaises(EvidenceError):
            require_complete(result)

    def test_transport_failures(self):
        lines = self.selected(VECTOR)
        for bad in (lines[1:], lines[:-1], lines + lines[-1:], [lines[0][:-2] + '0\n'] + lines[1:],
                    lines[:-1] + [mutate(lines[-1], 'dropped=0', 'dropped=1')],
                    lines[:-1] + [mutate(lines[-1], 'sql_status=ok', 'sql_status=error')]):
            with self.subTest(bad=bad[-1]), self.assertRaises(EvidenceError):
                inspect(bad, VECTOR, 'vector', '0:0')

    def test_identity_and_scan_integrity(self):
        lines = self.selected(VECTOR)
        for index, old, new in [(0, 'producer_cte=0:0', 'producer_cte=0:1'),
                                (2, 'rows=4', 'rows=3'),
                                (3, 'attempt=1', 'attempt=2'),
                                (4, 'scan_starts=1', 'scan_starts=2')]:
            bad = lines.copy(); bad[index] = mutate(bad[index], old, new)
            with self.subTest(index=index), self.assertRaises(EvidenceError):
                inspect(bad, VECTOR, 'vector', '0:0')
        lines = self.selected(LEGACY)
        for index, old, new in [(12, 'memo_generation=1', 'memo_generation=2'),
                                (6, 'physical_scan_id=2', 'physical_scan_id=1'),
                                (10, 'cte_ordinal=0', 'cte_ordinal=1')]:
            bad = lines.copy(); bad[index] = mutate(bad[index], old, new)
            with self.subTest(index=index), self.assertRaises(EvidenceError):
                inspect(bad, LEGACY, 'legacy', '0:0')

    def test_wrong_route_and_failure(self):
        with self.assertRaises(EvidenceError):
            inspect(self.lines, VECTOR, 'legacy', '0:0')
        bad = self.selected(VECTOR)
        bad[3] = mutate(bad[3], 'status=ok', 'status=error')
        with self.assertRaises(EvidenceError):
            inspect(bad, VECTOR, 'vector', '0:0')

    def test_latest_consumer_events_and_identity_rejection(self):
        path = LOG.with_name('w4_cte_consumers.txt')
        lines = path.read_text().splitlines(keepends=True)
        vector = '84495a46-1b03-42b7-9933-0442c95fa6dc'
        legacy = '25142bef-6836-490d-a968-059168a7163a'
        result = inspect(lines, vector, 'vector', '0:0')
        self.assertEqual([e['consumer'] for e in result['cursor_closes']], ['max', 'join'])
        self.assertEqual(set(result['stage_cpu']), {'scan_group', 'append_seal'})
        self.assertEqual(len(inspect(lines, legacy, 'legacy', '0:0')['consumer_closes']), 3)
        self.assertFalse(result['complete'])
        with self.assertRaises(EvidenceError):
            require_complete(result)
        index = next(i for i, line in enumerate(lines)
                     if vector in line and 'event=consumer_cursor_close' in line)
        broken = lines.copy()
        broken[index] = mutate(broken[index], 'consumer_instance=1', 'consumer_instance=2')
        with self.assertRaises(EvidenceError):
            inspect(broken, vector, 'vector', '0:0')




def resequence(lines):
    """Create a shell-only mutation fixture, retaining authentic field syntax."""
    result = []
    for index, line in enumerate(lines, 1):
        body = line.split(' crc32=')[0]
        parts = body.split()
        parts = [f'seq={index}' if part.startswith('seq=') else
                 f'event_seq={index}' if part.startswith('event_seq=') else
                 f'at_ns={index * 10000000}' if part.startswith('at_ns=') else part
                 for part in parts]
        result.append(frame(' '.join(parts)))
    return result


class ContinuationTests(EvidenceTests):
    def rescan_fixture(self):
        # Two producer/scan sequences for mutation tests.
        original = self.selected(LEGACY)
        first = original[:11]
        second = []
        for line in original[:11]:
            body = line.split(' crc32=')[0]
            body = body.replace('producer_run=1', 'producer_run=2')
            body = body.replace('memo_generation=1', 'memo_generation=2')
            body = body.replace('physical_scan_id=1', 'physical_scan_id=3')
            body = body.replace('physical_scan_id=2', 'physical_scan_id=4')
            second.append(frame(body))
        evict = frame(f'mors_cte query_id={LEGACY} route=legacy seq=1 at_ns=1 event=memo_evict memo_generation=1 producer_run=1 budget_bytes=172 event_seq=1')
        return resequence(first + [evict] + second + original[-1:])

    def test_shell_eviction_then_distinct_physical_ids(self):
        result = inspect(self.rescan_fixture(), LEGACY, 'legacy', '0:0')
        self.assertEqual([s['id'] for s in result['physical_scans']], [1, 2, 3, 4])
        self.assertFalse(result['generations'][1]['live'])
        self.assertTrue(result['generations'][2]['live'])
        self.assertEqual(result['generations'][2]['producer_run'], 2)

    def test_actual_rescan_after_eviction(self):
        result = inspect(self.lines, LEGACY_RESCAN, 'legacy', '0:0')
        check_observed_counts(result, producer_starts=2, producer_completes=2, physical_scans=4)
        scans = [(scan['id'], scan['start']['producer_run'], scan['terminal']['rows'])
                 for scan in result['physical_scans']]
        self.assertEqual(scans, [(1, '1', '0'), (2, '1', '90'), (3, '2', '0'), (4, '2', '90')])
        self.assertFalse(result['generations'][1]['live'])
        with self.assertRaises(EvidenceError):
            require_complete(result)

    def test_actual_empty_vector_result(self):
        result = inspect(self.lines, VECTOR_EMPTY, 'vector', '0:0')
        self.assertEqual(result['vector_semantic_terminal']['status'], 'ok_empty')
        check_observed_counts(result, producer_starts=1, producer_completes=1, physical_scans=1)
        lines = self.selected(VECTOR_EMPTY)
        terminal = next(i for i, line in enumerate(lines) if 'event=execution_terminal ' in line)
        lines[terminal] = mutate(lines[terminal], 'status=ok_empty', 'status=ok')
        with self.assertRaisesRegex(EvidenceError, 'execution terminal'):
            inspect(lines, VECTOR_EMPTY, 'vector', '0:0')

    def test_reject_evict_reuse_and_invalid_ownership(self):
        good = self.rescan_fixture()
        # Lookup after eviction, mismatched eviction owner, reused scan ID,
        # scan after producer closed, and orphan scan producer.
        bad = good.copy()
        bad[13] = mutate(bad[13], 'hit=false memo_generation=none producer_run=none producer_cte=none',
                         'hit=true memo_generation=1 producer_run=1 producer_cte=0:0')
        variants = [bad]
        for index, old, new in [(11, 'producer_run=1', 'producer_run=2'),
                                (15, 'physical_scan_id=3', 'physical_scan_id=1'),
                                (15, 'producer_run=2', 'producer_run=9'),
                                (18, 'producer_run=2', 'producer_run=1')]:
            bad = good.copy(); bad[index] = mutate(bad[index], old, new); variants.append(bad)
        # Moving a scan after its producer terminal remains ordered on the wire.
        reordered = good.copy()
        moved = reordered.pop(6); reordered.insert(8, moved)
        variants.append(resequence(reordered))
        for bad in variants:
            with self.subTest(bad=bad), self.assertRaises(EvidenceError):
                inspect(bad, LEGACY, 'legacy', '0:0')

    def test_missing_cpu_and_bytes_are_separate_gaps(self):
        for query, route in [(LEGACY, 'legacy'), (VECTOR, 'vector')]:
            result = inspect(self.lines, query, route, '0:0')
            self.assertIn('actual delivered consumer bytes', result['gaps'])
            self.assertIn('per-stage CPU', result['gaps'])
            self.assertIn('consumer instance identity and actual cursor open/close association', result['gaps'])
            with self.assertRaises(EvidenceError):
                require_complete(result)

    def test_vector_overlap_of_snapshot_offsets_only(self):
        lines = self.selected(VECTOR)
        result = inspect(lines, VECTOR, 'vector', '0:0')
        self.assertEqual(result['snapshot_intervals']['overlap_ns'], 0)
        # A minimal counterexample demonstrates the interval calculation; it
        # does not claim an actual independently identified cursor instance.
        lines[4] = mutate(lines[4], 'join_open_ns=640416', 'join_open_ns=639000')
        result = inspect(lines, VECTOR, 'vector', '0:0')
        self.assertEqual(result['snapshot_intervals']['overlap_interval_ns'], [639000, 640083])
        self.assertEqual(result['snapshot_intervals']['overlap_ns'], 1083)
        lines[4] = mutate(lines[4], 'join_close_ns=641541', 'join_close_ns=638000')
        with self.assertRaises(EvidenceError):
            inspect(lines, VECTOR, 'vector', '0:0')

    def test_parameterized_counts_never_override_missing_evidence(self):
        rescan = inspect(self.rescan_fixture(), LEGACY, 'legacy', '0:0')
        check_observed_counts(rescan, producer_starts=2, producer_completes=2, physical_scans=4)
        with self.assertRaises(EvidenceError):
            check_observed_counts(rescan, producer_starts=1, producer_completes=1, physical_scans=4)
        with self.assertRaises(EvidenceError):
            require_complete(rescan)
        vector = inspect(self.lines, VECTOR, 'vector', '0:0')
        check_observed_counts(vector, producer_starts=1, producer_completes=1, physical_scans=1)
        with self.assertRaises(EvidenceError):
            check_observed_counts(vector, producer_starts=1, producer_completes=1, physical_scans=True)
        with self.assertRaises(EvidenceError):
            require_complete(vector)

    def test_duplicate_reference_is_not_guessed_into_instances(self):
        result = inspect(self.lines, LEGACY, 'legacy', '0:0')
        self.assertEqual(sum(e['consumer'] == 'max' for e in result['consumer_opens']), 2)
        self.assertEqual(sum(e['consumer'] == 'max' for e in result['consumer_closes']), 2)
        self.assertIsNone(result['snapshot_intervals'])
        self.assertIn('consumer instance identity and actual cursor open/close association', result['gaps'])

    def test_actual_failure_1205_fails_closed(self):
        query = '3c7db450-3fec-4179-87ff-60928dcf58ef'
        self.assertTrue(any('error_code=1205' in line for line in self.selected(query)))
        with self.assertRaises(EvidenceError):
            inspect(self.lines, query, 'vector', '0:0')

    def test_shared_transport_with_exec_frame(self):
        lines = self.selected(VECTOR)
        # mors_exec is part of transport sequence but not CTE semantic seq.
        execution = frame(f'mors_exec query_id="{VECTOR}" route=vector operator=example event_seq=2')
        mixed = [lines[0], execution]
        for index, line in enumerate(lines[1:], 3):
            body = line.split(' crc32=')[0]
            body = __import__('re').sub(r'event_seq=[0-9]+', f'event_seq={index}', body)
            mixed.append(frame(body))
        result = inspect(mixed, VECTOR, 'vector', '0:0')
        self.assertEqual(len(result['physical_scans']), 1)
        mixed[1] = mixed[1].replace('operator=example', 'operator=damaged')
        with self.assertRaises(EvidenceError):
            inspect(mixed, VECTOR, 'vector', '0:0')


class ConsumerContractTests(unittest.TestCase):
    CROSS_DECLARATION = '578f17e1-b818-466c-bcde-cb140b6e2fff'
    LEGACY = 'e6d5f481-81a0-41fa-adbb-a71ed8232e3a'
    VECTOR = '84495a46-1b03-42b7-9933-0442c95fa6dc'
    RESCAN = '4ecd5452-6707-4f2c-9643-4bce61eaac11'
    CANCELLED = '7b4ea6f3-48ad-4151-90f7-070e7c634a0d'

    @classmethod
    def setUpClass(cls):
        cls.lines = LOG.with_name('w4_cte_consumer_evidence.txt').read_text().splitlines(keepends=True)

    def test_distinct_declarations_share_actual_producer(self):
        result = inspect(self.lines, self.CROSS_DECLARATION, 'legacy', '0:0')
        check_observed_counts(result, producer_starts=0, producer_completes=0, physical_scans=0)
        replay = result['consumer_instances'][2]['close']
        self.assertEqual((replay['cte_ordinal'], replay['producer_cte'], replay['memo_generation']), ('0', '0:1', '1'))
        self.assertEqual(result['generations'][1]['declaration'], '0:1')
        producer = inspect(self.lines, self.CROSS_DECLARATION, 'legacy', '0:1')
        check_observed_counts(producer, producer_starts=1, producer_completes=1, physical_scans=0)

    def test_real_legacy_delivery_and_cpu_scope(self):
        result = inspect(self.lines, self.LEGACY, 'legacy', '0:0')
        closes = [pair['close'] for pair in result['consumer_instances'].values()]
        self.assertEqual([event['variable_payload_bytes'] for event in closes], ['9', '9'])
        self.assertEqual([event['cpu_scope'] for event in closes], ['execute_inclusive_producer_and_downstream'] * 2)
        self.assertEqual(result['stage_cpu'], {})
        self.assertFalse(result['complete'])
        rescan = inspect(self.lines, self.RESCAN, 'legacy', '0:0')
        check_observed_counts(rescan, producer_starts=2, producer_completes=2, physical_scans=4)

    def test_real_typed_cursor_and_stage_cpu(self):
        result = inspect(self.lines, self.VECTOR, 'vector', '0:0')
        closes = [pair['close'] for pair in result['consumer_instances'].values()]
        self.assertEqual([(e['consumer'], e['rows'], e['logical_slot_bytes'], e['memo_generation']) for e in closes],
                         [('max', '3', '48', '1'), ('join', '3', '72', '1')])
        self.assertTrue(all(e['read_payload_bytes'] == 'unavailable' for e in closes))
        self.assertGreater(int(result['stage_cpu']['scan_group']['cpu_ns']), 0)
        self.assertGreater(int(result['stage_cpu']['append_seal']['seal_cpu_ns']), 0)
        with self.assertRaises(EvidenceError):
            require_complete(result)
        with self.assertRaisesRegex(EvidenceError, 'SQL or transport failed'):
            inspect(self.lines, self.CANCELLED, 'vector', '0:0')

    def test_instance_owner_or_measurement_mutations_are_rejected(self):
        for query, route, event, old, new in [
            (self.CROSS_DECLARATION, 'legacy', 'event=consumer_close cte_scope=0 cte_ordinal=0', 'producer_cte=0:1', 'producer_cte=0:0'),
            (self.LEGACY, 'legacy', 'event=consumer_open cte_scope=0 cte_ordinal=0 ref_factor=0', 'consumer_instance=2', 'consumer_instance=1'),
            (self.VECTOR, 'vector', 'event=consumer_cursor_close', 'memo_generation=1', 'memo_generation=2'),
            (self.VECTOR, 'vector', 'event=consumer_cursor_close', 'logical_slot_bytes=48', 'logical_slot_bytes=49'),
            (self.VECTOR, 'vector', 'stage=scan_group', 'cpu_scope=thread_inclusive_scan_decode_group_io_callbacks', 'cpu_scope=exclusive'),
        ]:
            lines = [line for line in self.lines if f'query_id={query} ' in line]
            index = next(i for i, line in enumerate(lines) if event in line)
            lines[index] = mutate(lines[index], old, new)
            with self.subTest(event=event, old=old), self.assertRaises(EvidenceError):
                inspect(lines, query, route, '0:0')


if __name__ == '__main__':
    unittest.main()
