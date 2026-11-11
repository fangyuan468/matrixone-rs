import unittest

from cj_session_setting_regression import classification, exit_code, guard_preserved


def report(success=1, failed=0, ignored=0, abnormal=0):
    total = success + failed + ignored + abnormal
    counts = {"total": total, "success": success, "failed": failed,
              "ignored": ignored, "abnormal": abnormal}
    return {"files": [{"file": "cases/x.sql", **counts}], "summary": counts.copy(),
            "tester_exit_code": 1 if failed or abnormal else 0,
            "unreported_files": [], "unexecuted_files": []}


class StatusTest(unittest.TestCase):
    def test_distinguishes_ignored_and_incomplete_results(self):
        for sample, expected in [
            (report(), "passed"),
            (report(1, ignored=2), "passed_with_upstream_ignored"),
            (report(0, ignored=2), "upstream_ignored"),
            (report(0), "unexecuted"),
            (report(1, failed=1, ignored=1), "failed"),
            (report(1, failed=1, abnormal=1), "abnormal"),
        ]:
            with self.subTest(expected=expected):
                self.assertEqual(classification(sample), expected)

    def test_infrastructure_has_precedence_over_sql_outcomes(self):
        sample = report(1, failed=1)
        sample["infrastructure_errors"] = ["cleanup failed"]
        self.assertEqual(classification(sample), "infrastructure_error")
        sample = report()
        sample["unreported_files"] = ["missing.sql"]
        self.assertEqual(classification(sample), "unexecuted")
        sample = report()
        sample["tester_exit_code"] = 1
        self.assertEqual(classification(sample), "infrastructure_error")
        sample = report(1, failed=1)
        sample["tester_exit_code"] = 137
        self.assertEqual(classification(sample), "infrastructure_error")
        sample = report()
        sample["summary"]["success"] = 0
        self.assertEqual(classification(sample), "infrastructure_error")

    def test_guard_checks_the_compared_range(self):
        baseline = {"counts": {"total": 3, "success": 2, "ignored": 1}}
        sample = report(2, ignored=1)
        sample["classification"] = classification(sample)
        self.assertTrue(guard_preserved(sample, baseline))
        sample = report(1, ignored=2)
        sample["classification"] = classification(sample)
        self.assertFalse(guard_preserved(sample, baseline))

    def test_exit_requires_complete_pass_even_when_guard_is_preserved(self):
        summary = {"guard_regressions": [], "status_counts": {"passed": 1,
                   "passed_with_upstream_ignored": 0}}
        self.assertEqual(exit_code(summary), 0)
        summary["status_counts"]["passed_with_upstream_ignored"] = 1
        self.assertEqual(exit_code(summary), 1)
        summary["status_counts"]["passed_with_upstream_ignored"] = 0
        summary["guard_regressions"] = ["cases/x.sql"]
        self.assertEqual(exit_code(summary), 1)


if __name__ == "__main__":
    unittest.main()
