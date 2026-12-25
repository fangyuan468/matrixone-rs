import unittest

if __package__:
    from .c08_release import layout_intervals, validate, validate_sensitive, validate_sort_cleanup
else:
    from c08_release import layout_intervals, validate, validate_sensitive, validate_sort_cleanup


class ReleaseEvidence(unittest.TestCase):
    def setUp(self):
        self.row = dict(case="sort", label="sort", requested=8, effective=8, host=8,
                        rss_kib=20000, producer_us=5, user_us=4, sys_us=1,
                        lanes=8, peak_permits=8, exit=0, budget=0, active=0, spill=0,
                        empty=True, cache=[0, 24, 0, 0, 0], startup_ns=5, wall_ns=10,
                        process_ns=20, open_ns=2, partitions=0, bytes=0,
                        sorted_disk=False, hooks=[0, 0, 0], rows="100000", page="b"*64,
                        result_sha256="a"*64, columns_sha256="c"*64, schema_sha256="d"*64)
        self.expected = {}
        validate(self.row, self.expected)

    def test_rejects_invalid_sample(self):
        for key, value in dict(host=4, effective=4, producer_us=0, rss_kib=0, lanes=0, peak_permits=9,
                               exit=1, budget=1, active=1, spill=1, empty=False,
                               cache=[0, 0, 0, 1, 0], wall_ns=14, rows="99999",
                               page="a"*64, result_sha256="e"*64,
                               columns_sha256="f"*64, schema_sha256="a"*64).items():
            with self.subTest(key=key), self.assertRaises(ValueError):
                validate(self.row | {key: value}, self.expected)

    def test_cursor_exhaustion_keeps_effective_limit(self):
        validate(self.row | dict(lanes=7), self.expected)
        for change in (dict(lanes=9), dict(lanes=1), dict(effective=4, lanes=4, peak_permits=4)):
            with self.assertRaises(ValueError):
                validate(self.row | change, self.expected)

    def test_external_sort_requires_runs_and_order(self):
        row = self.row | dict(case="sort_disk", label="sort_disk", hooks=[0, 3, 0],
                              partitions=4, bytes=100, sorted_disk=True)
        validate(row, self.expected)
        for change in (dict(hooks=[0, 0, 0]), dict(bytes=0), dict(result_sha256="f"*64)):
            with self.assertRaises(ValueError):
                validate(row | change, self.expected)

    def test_join_input_lanes_cannot_prove_build(self):
        row = self.row | dict(case="join", label="join", lanes=8, join_tasks=7, scan_lanes=0,
                              hooks=[1, 0, 0], filter=[1, 2])
        validate(row, self.expected)
        for change in (dict(lanes=0), dict(join_tasks=0, scan_lanes=8), dict(join_tasks=6),
                       dict(scan_lanes=2), dict(effective=4, lanes=4, join_tasks=3),
                       dict(result_sha256="bad"), dict(active=1), dict(spill=1),
                       dict(hooks=[0, 0, 0]), dict(filter=[0, 0])):
            with self.assertRaises(ValueError):
                validate(row | change, self.expected)

    def test_nested_requires_real_probes(self):
        row = self.row | dict(case="exists", label="exists", lanes=0,
                              hooks=[0, 0, 900], nested=[1, 1, 6000])
        validate(row, self.expected)
        for change in (dict(hooks=[0, 0, 0]), dict(nested=[1, 1, 0])):
            with self.assertRaises(ValueError):
                validate(row | change, self.expected)

    def phase_sample(self, case):
        keys = ["input", "reply", "hash", "ordered_hash"]
        if case != "sort_control":
            keys += ["prepare", "compare"]
            keys += ["write", "merge"] if case == "sort_disk" else ["select"]
        row = self.row | dict(case=case, label=case, multiset="e"*64, copy_ns=1,
                              producer_only=True, empty_hook=[20, 15, 10000],
                              phases={k: [1, 1, 1] for k in keys})
        if case == "sort_disk":
            row.update(sorted_disk=True, hooks=[0, 3, 0], partitions=4, bytes=100)
            row["phases"]["write"][2] = 4
        return row

    def test_control_compares_bags_and_metadata(self):
        expected = {}
        validate(self.phase_sample("sort"), expected, phases=True)
        control = self.phase_sample("sort_control") | dict(result_sha256="f"*64)
        validate(control, expected, phases=True)
        for change in (dict(rows="99999"), dict(multiset="f"*64),
                       dict(columns_sha256="f"*64), dict(schema_sha256="f"*64),
                       dict(effective=4, lanes=4, peak_permits=4)):
            with self.subTest(change=change), self.assertRaises(ValueError):
                validate(control | change, expected, phases=True)

    def test_phase_integrity_and_spill(self):
        row = self.phase_sample("sort_disk")
        expected = {}
        validate(row, expected, phases=True)
        phases = row["phases"]
        for change in (dict(phases={}), dict(producer_only=False),
                       dict(phases=phases | dict(write=[1, 1, 3])),
                       dict(phases=phases | dict(compare=[1, -1, 1])),
                       dict(phases=phases | dict(reply=[-1, 1, 1])),
                       dict(phases=phases | dict(merge=[10, 1, 1])),
                       dict(bytes=0), dict(budget=1), dict(spill=1),
                       dict(empty=False), dict(active=1)):
            with self.subTest(change=change), self.assertRaises(ValueError):
                validate(row | change, expected, phases=True)

    def layout_sample(self, hot, cold, batches):
        row = self.phase_sample("sort")
        times = row["phases"]
        del times["prepare"]
        for tier, n in (("hot", hot), ("cold", batches)):
            times[tier] = [100, 50, 1]
            for key in ("projection", "decode", "prepare"):
                times[tier+"_"+key] = [2, 1, n]
        return row | dict(layout="hot-heavy" if hot == 93856 else "cold-heavy",
                          hot_rows=hot, cold_rows=cold, cold_blocks=24,
                          hot_morsels=hot, cold_morsels=batches, workers_used=8,
                          effective_workers=8, wall_ns=300, process_ns=400)

    def test_layout_evidence(self):
        expected = {}
        hot = self.layout_sample(93856, 6144, 24)
        cold = self.layout_sample(4000, 96000, 96)
        validate(hot, expected, phases=True)
        validate(cold, expected, phases=True)
        intervals = layout_intervals(cold)
        self.assertEqual(intervals["cold"], [106, 53, 1])
        self.assertEqual(intervals["prepare est"][2], 4096)
        self.assertEqual(intervals["cold_prepare est"], [9.6, 4.8, 96])
        for key, bad in dict(layout="hot-heavy", hot_rows=3999, cold_rows=96001,
                             hot_morsels=4001, cold_morsels=95, cold_blocks=23,
                             workers_used=4, effective_workers=4, page="f"*64,
                             multiset="f"*64, result_sha256="f"*64).items():
            with self.subTest(key=key), self.assertRaises(ValueError):
                validate(cold | {key: bad}, expected, phases=True)
        for key in ("hot", "cold", "hot_decode", "cold_projection", "cold_prepare"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                validate(cold | dict(phases=cold["phases"] | {key: [1, 1, 97]}),
                         expected, phases=True)

    def test_cancel_and_failure_cleanup(self):
        suffix = " budget_used=0 spill_used_after=0 root_empty=true"
        log = ("C08_CANCEL label=order_by_cancel error_code=1317" + suffix
               + "\nC08_SORT_FAILURE error_code=1037" + suffix)
        validate_sort_cleanup(log)
        for field, invalid in (("budget_used=0", "budget_used=1"),
                               ("spill_used_after=0", "spill_used_after=1"),
                               ("root_empty=true", "root_empty=false")):
            for index in (0, 1):
                lines = log.splitlines()
                lines[index] = lines[index].replace(field, invalid)
                with self.assertRaises(ValueError):
                    validate_sort_cleanup("\n".join(lines))

    def test_sensitivity_requires_matched_shape_and_batch_counts(self):
        row = self.layout_sample(4000, 96000, 96) | dict(
            size=100000, width=16, threshold=134217728, rep=3, budget_peak=20,
            input_batches=4096, output_batches=1)
        expected = {}
        args = (expected, (100000, 16, 134217728), "cold-heavy", "sort", 8, 3, True)
        validate_sensitive(row, *args)
        for key, bad in dict(size=25000, width=64, threshold=0, rep=4, hot_rows=3000,
                             cold_blocks=23, input_batches=96, output_batches=2,
                             budget_peak=0, columns_sha256="1"*64, multiset="2"*64,
                             page="3"*64, result_sha256="4"*64).items():
            with self.subTest(key=key), self.assertRaises(ValueError):
                validate_sensitive(row | {key: bad}, *args)

    def test_run_levels_must_separate_even_with_valid_spill_metrics(self):
        row = self.layout_sample(4000, 96000, 96) | dict(
            size=100000, width=0, rep=0, budget_peak=20, case="sort_disk",
            label="sort_disk", sorted_disk=True, input_batches=4096, output_batches=1)
        del row["phases"]["select"]
        expected = {}

        def external(threshold, runs):
            times = row["phases"] | dict(compare=[1, 1, runs], write=[1, 1, runs], merge=[1, 1, 1])
            sample = row | dict(threshold=threshold, hooks=[0, runs-1, 0],
                                partitions=runs, bytes=100, phases=times)
            validate_sensitive(sample, expected, (100000, 0, threshold),
                               "cold-heavy", "sort_disk", 8, 0, True)

        external(3200000, 4)
        external(262144, 43)
        for threshold, runs in ((262144, 4), (3200000, 44)):
            with self.assertRaises(ValueError):
                external(threshold, runs)
