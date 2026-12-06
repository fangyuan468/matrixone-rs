import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from mo_compare import OFFICIAL_FILES, official_selection, summarize_report
from mo_regression import external_endpoint


class CompareTests(unittest.TestCase):
    def test_external_endpoint_is_loopback_non_6001(self):
        self.assertEqual(external_endpoint("127.0.0.1:16021"), ("127.0.0.1", 16021))
        for value in ["127.0.0.1:6001", "localhost:6001", "example.com:16021", "127.0.0.1", "127.0.0.1:0"]:
            with self.subTest(value=value), self.assertRaises(ValueError):
                external_endpoint(value)

    def test_summary_requires_both_targets_and_preserves_errors(self):
        base = {"correctness_eligible": True, "errors": 0, "batches": 3,
                "median_latency_ns": 100, "median_throughput_operations_per_second": 10,
                "mean_container_cpus": 1}
        report = {"run_id": "test", "workload_sha256": "digest", "parameters": {"repeat": 3},
                  "comparisons": [{"phase": "capability", "scope": "s", "statement_index": 0,
                                   "status": "row_mismatch", "rows_match": False, "column_names_match": True,
                                   "column_types_match": True, "affected_rows_match": True,
                                   "known_approximation": "mo_async_approximate_table_rows"}],
                  "performance_skips": [{"query_id": "different", "status": "row_mismatch", "reason": "values"}],
                  "performance_summaries": [
                      dict(base, query_id="q", target="mo", concurrency=1),
                      dict(base, query_id="q", target="rust", concurrency=1,
                           median_latency_ns=50, median_throughput_operations_per_second=20, mean_container_cpus=0.5),
                      dict(base, query_id="bad", target="mo", concurrency=1),
                      dict(base, query_id="bad", target="rust", concurrency=1, errors=1)],
                  "storage": [{"target": "mo", "phase": "before", "apparent_bytes": 100, "allocated_kib": 10},
                              {"target": "mo", "phase": "after", "apparent_bytes": 150, "allocated_kib": 14}],
                  "user_development_replacement_line_complete": False,
                  "full_matrixflow_product_accepted": False}
        summary = summarize_report(report)
        eligible = next(item for item in summary["performance"] if item["query_id"] == "q")
        bad = next(item for item in summary["performance"] if item["query_id"] == "bad")
        self.assertTrue(eligible["eligible_for_comparison"])
        self.assertEqual(eligible["ratios"]["rust_median_latency_over_mo"], 0.5)
        self.assertEqual(eligible["ratios"]["rust_median_throughput_over_mo"], 2)
        self.assertFalse(bad["eligible_for_comparison"])
        self.assertIsNone(bad["ratios"])
        self.assertEqual(summary["storage_delta"]["mo"], {"apparent_bytes": 50, "allocated_kib": 4})
        self.assertEqual(summary["comparison_status_counts"], {"row_mismatch": 1})
        self.assertEqual(len(summary["known_approximate_stats_differences"]), 1)
        self.assertEqual(summary["unexpected_non_match_comparisons"], [])
        self.assertEqual(summary["performance_skips"][0]["query_id"], "different")

    def test_official_selection_requires_all_four_complete_files(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            records = [dict(file=name, total=2, success=2, failed=0, ignored=0, abnormal=0)
                       for name in OFFICIAL_FILES]
            summary = {"tester_exit_code": 0, "status": "passed", "scope": "benchmark/tpch",
                       "summary": {"file": "SUMMARY"}, "files": records, "timed_out": False,
                       "upstream_skipped_files": [], "file_infrastructure_errors": {}}
            (root / "summary.json").write_text(json.dumps(summary))
            selected = official_selection(root)
            self.assertTrue(selected["selected_official_files_accepted"])
            records[2]["ignored"] = 1
            (root / "summary.json").write_text(json.dumps(summary))
            selected = official_selection(root)
            self.assertFalse(selected["selected_official_files_accepted"])
            self.assertFalse(selected["selected_files"][2]["strict_complete"])
            self.assertEqual(len(selected["selected_files"]), 4)


if __name__ == "__main__":
    unittest.main()
