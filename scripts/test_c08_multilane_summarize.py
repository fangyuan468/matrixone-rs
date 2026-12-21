import importlib.util
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).with_name("c08_multilane_summarize.py")
SPEC = importlib.util.spec_from_file_location("c08_multilane_summarize", SCRIPT)
SUMMARIZE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SUMMARIZE)


class C08SummarizeTest(unittest.TestCase):
    def scenario_text(self):
        lines = [
            "C08_FIXTURE requested_workers=unset available_workers=4 effective_workers=2 cold_blocks=8 sort_blocks=8 "
            "cold_rows=12000 build_rows=2500 probe_rows=2500 sort_rows=12000 outer_rows=3000 inner_rows=900",
        ]
        for label in sorted(SUMMARIZE.METRIC_LABELS):
            workers = 2 if label in SUMMARIZE.PARALLEL_INPUT_LABELS else 0
            subquery = 1 if label in SUMMARIZE.CORRELATED_LABELS else 0
            exists_rows = 1 if label == "correlated_exists" else 0
            mark_rows = 1 if label == "correlated_in" else 0
            lines.append(
                "C08_METRIC "
                f"label={label} requested_workers=unset effective_workers=2 wall_ns=100 rows=1 "
                f"result_sha256={'a' * 64} workers_used={workers} max_active_permits=2 active_permits=0 "
                "budget_peak=1024 budget_used=0 spill_partitions=0 spill_bytes=0 runtime_filters=0 "
                "rf_pruned_rows=0 sort_spilled=false object_cache_delta=(0, 0, 0, 0, 0) "
                "cpu_wait_delta=(0, 0) "
                f"subquery_builds={subquery} dependent_plans={subquery} subquery_probes={subquery} "
                f"batch_exists_rows={exists_rows} batch_mark_rows={mark_rows}"
            )
        for label in sorted(SUMMARIZE.RESULT_LABELS):
            lines.append(
                f"C08_RESULT label={label} rows=1 result_sha256={'a' * 64} "
                f"columns_sha256={'b' * 64} schema_sha256={'c' * 64}"
            )
        for label in sorted(SUMMARIZE.METRIC_LABELS):
            lines.append(f"C08_RESOURCE label={label} spill_used_after=0")
        for label in sorted(SUMMARIZE.PARALLEL_INPUT_LABELS):
            blocks = 8
            lines.append(
                f"C08_WORKER_ASSERT label={label} requested_workers=unset available_workers=4 "
                f"effective_workers=2 fixture_blocks={blocks} workers_used=2"
            )
        for label in sorted(SUMMARIZE.CANCEL_LABELS):
            lines.append(
                f"C08_CANCEL label={label} entered_ns=1 cancelled_ns=2 finished_ns=3 "
                "error_code=1317 budget_used=0 spill_used_after=0 root_empty=true"
            )
        for label in sorted(SUMMARIZE.BUDGET_LABELS):
            lines.append(
                f"C08_BUDGET label={label} entered_ns=1 finished_ns=3 error_code=1037 "
                "used_before_release=1 used_after_release=0 spill_used_after=0 root_empty=true"
            )
        for label in sorted(SUMMARIZE.BOUNDARY_LABELS):
            lines.append(
                f"C08_BOUNDARY label={label} input_scan_workers_used=0 "
                "hash_join_body=producer_serial build=producer probe=producer "
                "runtime_filter=producer result_merge=producer spill=producer"
            )
        lines.extend(
            [
                "C08_SORT_FAILURE error_code=1037 budget_used=0 spill_used_after=0 root_empty=true",
                "C08_FAULT budget_insufficient code=1037 parent_used=0 spill_used_after=0 root_empty=true",
                "C08_FAULT cancelled code=1317 reexecute=begin budget_used=0 spill_used_after=0 root_empty=true",
                "RSS_SAMPLE pid=1 peak_vm_hwm_kib=123",
            ]
        )
        return "\n".join(lines) + "\n"

    def fairness_text(self):
        lines = []
        for concurrency in (2, 4):
            lines.append(
                f"C08_FAIRNESS config=default concurrency={concurrency} requested_workers=unset "
                "available_workers=4 effective_workers=2 fixture_blocks=2 "
                "launch_barrier_passed=true launch_policy=simultaneous "
                f"launch_order={[index for index in range(concurrency)]} "
                f"entered_order={[index for index in range(concurrency)]} "
                "single_query_ms=100.0 deadline_ms=2000.0 "
                "index0_entered_ns=2 index0_cancelled_ns=3 index0_finished_ns=4 results=[] "
                "cpu_wait_delta=(0, 0) active_permits=0"
            )
            for index in range(concurrency):
                if index == 0:
                    rows = "None"
                    error = "Some(1317)"
                    result_hash = "None"
                    cancelled = "Some(3)"
                else:
                    rows = "Some(20000)"
                    error = "None"
                    result_hash = f'Some("{"a" * 64}")'
                    cancelled = "None"
                lines.append(
                    f"C08_FAIR_QUERY config=default requested_workers=unset available_workers=4 "
                    f"effective_workers=2 concurrency={concurrency} index={index} launch_seq={index} launch_ns=1 "
                    f"entered_seq={index} entered_ns=2 cancelled_ns={cancelled} finished_ns=4 rows={rows} error_code={error} "
                    f"result_sha256={result_hash} budget_peak=1024 budget_used=0 spill_partitions=0 "
                    "spill_bytes=0 cpu_wait_delta=(0, 0) spill_root_empty=true"
                )
        return "\n".join(lines) + "\n"

    def assert_bad_scenario(self, text):
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_scenario(text, "synthetic", "default")

    def test_valid_scenario(self):
        SUMMARIZE.validate_scenario(self.scenario_text(), "synthetic", "default")

    def test_field_deletion(self):
        text = self.scenario_text().replace(" root_empty=true", "", 1)
        self.assert_bad_scenario(text)

    def test_field_alteration(self):
        text = self.scenario_text().replace("error_code=1317", "error_code=999", 1)
        self.assert_bad_scenario(text)

    def test_duplicate_record(self):
        line = "C08_RESOURCE label=cold_scan_aggregate spill_used_after=0\n"
        self.assert_bad_scenario(self.scenario_text() + line)

    def test_unknown_label(self):
        text = self.scenario_text().replace(
            "C08_RESULT label=cold_scan_aggregate", "C08_RESULT label=unknown", 1
        )
        self.assert_bad_scenario(text)

    def test_configuration_rename(self):
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_scenario(self.scenario_text(), "synthetic", "1")

    def test_nonzero_exit(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for config in SUMMARIZE.CONFIGS:
                for repeat in SUMMARIZE.REPEATS:
                    stem = f"scenarios-{config}-r{repeat}"
                    (root / f"{stem}.log").write_text("\n")
                    (root / f"{stem}.exit").write_text("1" if config == "default" and repeat == 1 else "0")
            with self.assertRaises(RuntimeError):
                SUMMARIZE.read_runs(root, "scenarios")

    def test_resource_value_nonzero(self):
        text = self.scenario_text().replace(
            "C08_RESOURCE label=cold_scan_aggregate spill_used_after=0",
            "C08_RESOURCE label=cold_scan_aggregate spill_used_after=1",
        )
        self.assert_bad_scenario(text)

    def test_rows_mismatch(self):
        text = self.scenario_text().replace(
            "C08_RESULT label=cold_scan_aggregate rows=1",
            "C08_RESULT label=cold_scan_aggregate rows=2",
        )
        self.assert_bad_scenario(text)

    def test_fairness_query_configuration_binding(self):
        text = self.fairness_text()
        SUMMARIZE.validate_fairness(text, "synthetic", "default")
        text = text.replace("C08_FAIR_QUERY config=default", "C08_FAIR_QUERY config=1", 1)
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_entered_order_missing(self):
        text = self.fairness_text().replace("entered_order=[0, 1]", "entered_order=[0]", 1)
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_entered_order_duplicate(self):
        text = self.fairness_text().replace("entered_order=[0, 1]", "entered_order=[0, 0]", 1)
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_entered_order_unknown_index(self):
        text = self.fairness_text().replace("entered_order=[0, 1]", "entered_order=[0, 2]", 1)
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_rejects_index_zero_priority_launch(self):
        text = self.fairness_text().replace(
            "launch_policy=simultaneous", "launch_policy=index0_first", 1
        )
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_rejects_summary_entered_timestamp_mismatch(self):
        text = self.fairness_text().replace("index0_entered_ns=2", "index0_entered_ns=1", 1)
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_rejects_summary_cancelled_timestamp_mismatch(self):
        text = self.fairness_text().replace("index0_cancelled_ns=3", "index0_cancelled_ns=2", 1)
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_rejects_summary_finished_timestamp_mismatch(self):
        text = self.fairness_text().replace("index0_finished_ns=4", "index0_finished_ns=3", 1)
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_rejects_entered_sequence_binding(self):
        text = self.fairness_text().replace("index=1 launch_seq=1 launch_ns=1 entered_seq=1", "index=1 launch_seq=1 launch_ns=1 entered_seq=0", 1)
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_rejects_launch_sequence_binding(self):
        text = self.fairness_text().replace("index=1 launch_seq=1 launch_ns=1", "index=1 launch_seq=0 launch_ns=1", 1)
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_rejects_query_unknown_index(self):
        text = self.fairness_text().replace("concurrency=2 index=1", "concurrency=2 index=2", 1)
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_rejects_duplicate_launch_sequence(self):
        text = self.fairness_text().replace(
            "concurrency=2 index=1 launch_seq=1", "concurrency=2 index=1 launch_seq=0", 1
        )
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_fairness_rejects_missing_entered_sequence(self):
        text = self.fairness_text().replace(
            "concurrency=2 index=1 launch_seq=1 launch_ns=1 entered_seq=1",
            "concurrency=2 index=1 launch_seq=1 launch_ns=1 entered_seq=2",
            1,
        )
        with self.assertRaises(RuntimeError):
            SUMMARIZE.validate_fairness(text, "synthetic", "default")

    def test_old_formal_root_name_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scenarios-default.log").write_text("")
            with self.assertRaises(RuntimeError):
                SUMMARIZE.reject_unexpected_root_files(root)


if __name__ == "__main__":
    unittest.main()
