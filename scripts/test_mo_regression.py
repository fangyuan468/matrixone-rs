import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock

from mo_regression import assess, first_mismatches, infrastructure_errors, parse_report, tester_events, wait_for_server
from mo_regression_suite import file_outcomes, inventory


class ReportTests(unittest.TestCase):
    def test_failed_bind_is_not_readiness(self):
        with TemporaryDirectory() as directory:
            log = Path(directory) / "server.log"
            log.write_text("listen tcp 127.0.0.1:0: bind: operation not permitted\n")
            with self.assertRaisesRegex(RuntimeError, "operation not permitted"):
                wait_for_server(Mock(poll=Mock(return_value=1)), log)
            log.write_text("diagnostic before ready\nmo-rust local-alpha listening on 127.0.0.1:1234; ready\n")
            self.assertEqual(wait_for_server(Mock(poll=Mock(return_value=None)), log), 1234)
            with self.assertRaises(RuntimeError):
                wait_for_server(Mock(poll=Mock(return_value=1)), log)

    def test_inventory_and_outcomes_preserve_missing_blocked_and_ignored(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            for name in ["a.sql", "b.test", "c.sql"]:
                (root / name).write_text("SELECT 1;")
            (root / "a.result").write_text("SELECT 1;\n1\n")
            cases = inventory(root)
            self.assertIsNone(cases[1]["result_sha256"])
            records = [{"evidence": "domain", "error": "startup failed", "files": [],
                        "unreported_files": ["c.sql"]},
                       {"evidence": "other", "files": [dict(file="cases/a.sql", total=2,
                        success=0, failed=0, ignored=2, abnormal=0), dict(file="cases/b.test",
                        total=1, success=0, failed=0, ignored=0, abnormal=1)]}]
            outcomes = file_outcomes(cases, records)
            self.assertEqual([f["status"] for f in outcomes],
                             ["upstream_ignored", "abnormal", "unexecuted"])
            self.assertTrue(outcomes[2]["infrastructure_blocked"])
            self.assertIn("startup failed", outcomes[2]["reason"])

    def test_official_file_skip_and_serial_preparation_error_are_attributed(self):
        log = ("Start to execute the script file[cases/a.sql] now\n"
               "ERROR Failed to execute sql create database a\n"
               "The script file[cases/a.sql] has been executed\n"
               "Has skipped the script file [cases/b.sql]\n"
               "Start to execute the script file[cases/c.sql] now\n"
               "The script file[cases/c.sql] has been executed\n")
        skipped, errors, global_errors = tester_events(log)
        self.assertEqual(skipped, ["b.sql"])
        self.assertEqual(list(errors), ["a.sql"])
        self.assertEqual(global_errors, [])
        cases = [dict(file=f) for f in ["a.sql", "b.sql", "c.sql"]]
        entries = [dict(file="cases/a.sql", total=1, success=0, failed=1, ignored=0, abnormal=0),
                   dict(file="cases/b.sql", total=0, success=0, failed=0, ignored=0, abnormal=0),
                   dict(file="cases/c.sql", total=1, success=1, failed=0, ignored=0, abnormal=0)]
        outcomes = file_outcomes(cases, [dict(evidence="domain", files=entries,
                                  upstream_skipped_files=skipped, file_infrastructure_errors=errors,
                                  global_infrastructure_errors=global_errors)])
        self.assertEqual([f["status"] for f in outcomes], ["failed", "upstream_ignored", "passed"])
        self.assertEqual([f["infrastructure_blocked"] for f in outcomes], [True, False, False])
        summary = dict(file="SUMMARY", total=2, success=1, failed=1, ignored=0, abnormal=0)
        self.assertEqual(assess([summary, *entries], ["a.sql", "b.sql", "c.sql"], False, 1, skipped)
                         ["unexecuted_files"], [])

    def report(self, **changes):
        counts = dict(total=3, success=2, failed=0, ignored=1, abnormal=0)
        counts.update(changes)
        return [dict(file="SUMMARY", **counts), dict(file="cases/vector/a.sql", **counts)]

    def test_official_report_and_relative_paths(self):
        text = "[SUMMARY] COST : 1s, TOTAL :3, SUCCESS : 2, FAILED :0, IGNORED :1, ABNORAML :0"
        text += "\n[cases/vector/a.sql] COST :0.1s, TOTAL :3, SUCCESS :2, FAILED :0, IGNORED :1, ABNORAML :0"
        result = assess(parse_report(text), ["vector/a.sql"], False, 0)
        self.assertEqual(result["status"], "passed")
        self.assertEqual(result["unreported_files"], [])

    def test_no_results_never_passes(self):
        result = assess([], ["vector/a.sql"], False, 0)
        self.assertEqual(result["status"], "blocked")
        self.assertEqual(result["unreported_files"], ["vector/a.sql"])
        self.assertEqual(result["unexecuted_files"], ["vector/a.sql"])

    def test_partial_timeout_ignored_and_abnormal_never_pass(self):
        for entries, expected, timeout, code in [
            (self.report(), ["vector/a.sql", "vector/b.sql"], False, 0),
            (self.report(), ["vector/a.sql"], True, 0),
            (self.report(), ["vector/a.sql"], False, 1),
            (self.report(success=0, ignored=3), ["vector/a.sql"], False, 0),
            (self.report(total=9), ["vector/a.sql"], False, 0),
            (self.report(success=0, ignored=0, abnormal=3), ["vector/a.sql"], False, 0),
        ]:
            with self.subTest(entries=entries, expected=expected, timeout=timeout, code=code):
                self.assertNotEqual(assess(entries, expected, timeout, code)["status"], "passed")

    def test_mismatch_is_failed_and_abnormal_is_not_executed(self):
        self.assertEqual(assess(self.report(success=1, failed=1), ["vector/a.sql"], False, 1)["status"], "failed")
        result = assess(self.report(success=0, ignored=0, abnormal=3), ["vector/a.sql"], False, 1)
        self.assertEqual(result["unexecuted_files"], ["cases/vector/a.sql"])

    def test_duplicate_unexpected_or_inconsistent_file_counts_never_pass(self):
        entries = self.report()
        entries[0]["success"] += 1
        entries[0]["total"] += 1
        self.assertNotEqual(assess(entries, ["vector/a.sql"], False, 0)["status"], "passed")
        entries = self.report()
        entries.append(dict(entries[1]))
        self.assertNotEqual(assess(entries, ["vector/a.sql"], False, 0)["status"], "passed")

    def test_first_mismatch_preserves_multiline_sql_and_expected_result(self):
        block = ("[ERROR]\n[SCRIPT   FILE]: cases/a.sql\n[ROW    NUMBER]: 7\n"
                 "[SQL STATEMENT]: SELECT\n1;\n[EXPECT RESULT]:\n1\n1\n"
                 "[ACTUAL RESULT]:\nerror\n\n")
        result = first_mismatches(block + block.replace("7\n", "8\n"))
        self.assertEqual(len(result), 1)
        self.assertEqual(result[0]["row"], 7)
        self.assertEqual(result[0]["sql"], "SELECT\n1;")
        self.assertEqual(result[0]["expected"], "1\n1")

    def test_cleanup_failure_is_reported_as_infrastructure_error(self):
        log = ("INFO ready\nERROR Failed to drop database [mo_catalog]: permission denied\n"
               "ERROR Failed to execute sql: synccommit\n")
        self.assertEqual(len(infrastructure_errors(log)), 2)


if __name__ == "__main__":
    unittest.main()
