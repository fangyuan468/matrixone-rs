import unittest

from mo_regression import assess, first_mismatches, infrastructure_errors, parse_report


class ReportTests(unittest.TestCase):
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
