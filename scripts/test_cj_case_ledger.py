import unittest

import cj_case_ledger as ledger


def counts(success=0, failed=0, ignored=0, abnormal=0):
    return {
        "total": success + failed + ignored + abnormal,
        "success": success,
        "failed": failed,
        "ignored": ignored,
        "abnormal": abnormal,
    }


def attempt(values, *, infra=False, skipped=False, timed_out=False, phase="first"):
    return ledger.observation(phase, "test-evidence", values, infra,
                              upstream_skipped=skipped, timed_out=timed_out)


class CaseLedgerTest(unittest.TestCase):
    def test_isolation_replaces_the_first_file_result(self):
        history = [attempt(counts(abnormal=12)), attempt(counts(success=9), phase="isolated")]
        self.assertEqual(ledger.classify(ledger.latest_observation(history)), "passed")
        self.assertEqual(len(history), 2)

    def test_ignored_statements_are_not_full_passes(self):
        self.assertEqual(ledger.classify(attempt(counts(success=1, ignored=6))),
                         "passed_with_upstream_ignored")
        self.assertEqual(ledger.classify(attempt(counts(ignored=61))), "upstream_ignored")
        self.assertEqual(ledger.classify(attempt(counts(), skipped=True)), "upstream_ignored")

    def test_unfinished_and_infrastructure_take_precedence_over_failure(self):
        self.assertEqual(ledger.classify(attempt(counts(success=1, failed=2, abnormal=3))), "abnormal")
        self.assertEqual(ledger.classify(attempt(counts(failed=2), infra=True)), "infrastructure_error")
        self.assertEqual(ledger.classify(attempt(counts(abnormal=12))), "unexecuted")

    def test_timeout_does_not_reuse_old_result_and_long_retry_replaces_it(self):
        history = [attempt(counts(abnormal=4)), attempt(None, timed_out=True, phase="isolated")]
        self.assertEqual(ledger.classify(ledger.latest_observation(history)), "unexecuted")
        self.assertEqual(ledger.classify(attempt(counts(success=4), timed_out=True)), "abnormal")
        history.append(attempt(counts(success=322, failed=283, ignored=38), phase="long_retry"))
        self.assertEqual(ledger.classify(ledger.latest_observation(history)), "failed")

    def test_blocked_or_unexecuted_attempt_cannot_be_promoted_to_pass(self):
        blocked = ledger.observation("isolated", "test", counts(success=3), False, status="blocked")
        incomplete = ledger.observation("isolated", "test", counts(success=3), False,
                                       status="passed", unexecuted=True)
        self.assertEqual(ledger.classify(blocked), "abnormal")
        self.assertEqual(ledger.classify(incomplete), "abnormal")

    def test_duplicate_files_and_inconsistent_counts_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "duplicate"):
            ledger.unique_index([{"file": "a"}, {"file": "a"}], "file")
        with self.assertRaisesRegex(ValueError, "inconsistent"):
            ledger.report_counts({**counts(success=1), "total": 2})

    def test_first_mismatch_labels_are_observations_not_assumed_causes(self):
        self.assertEqual(ledger.mismatch_signal("function is not implemented"), "function_dispatch")
        self.assertEqual(ledger.mismatch_signal("sql parser error: expected ON"), "parser_error_observed")
        self.assertEqual(ledger.mismatch_signal("table x does not exist"), "relation_missing_possible_cascade")
        self.assertEqual(ledger.mismatch_signal("type TINYINT is not implemented"), "type_rejection_excluded")
        self.assertEqual(ledger.mismatch_signal("different result"), "unclassified_difference")


if __name__ == "__main__":
    unittest.main()
