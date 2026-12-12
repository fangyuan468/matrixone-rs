import unittest
import argparse
import hashlib
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

from mo_regression import (assess, case_files, case_result_digest, comment_only_files, copy_fixture_tree, first_mismatches,
                           infrastructure_errors, parse_report, run, session_fixture_password, tester_events,
                           wait_for_server)
from mo_regression_suite import file_outcomes, inventory
from mo_regression_report import build_report, ddl_clusters, merge, scope_digest, summarize
from mo_regression_isolate import selected_files, validate_records
import mo_regression_isolate
import mo_regression_suite


def fixture_report(options, case_root, *, success=1, ignored=0, abnormal=0):
    case_root = case_root.resolve()
    files = case_files(case_root, options.scope)
    counts = dict(total=success + ignored + abnormal, success=success, failed=0,
                  ignored=ignored, abnormal=abnormal)
    return dict(scope=options.scope, case_files=len(files), binary_sha256=hashlib.sha256(b"frozen").hexdigest(),
                transaction_isolation=options.transaction_isolation, metadata_compared=True,
                case_result_sha256=case_result_digest(case_root, files), status="passed",
                summary=counts, files=[dict(counts, file=f"cases/{files[0].relative_to(case_root)}")],
                timed_out=False, tester_exit_code=0)


class SuiteTests(unittest.TestCase):
    def test_formal_pessimistic_domain_uses_only_its_declared_system_fixture(self):
        opts = argparse.Namespace(mo_source=Path("mo"), tester_source=Path("tester"), timeout=90)
        with TemporaryDirectory() as directory:
            root = Path(directory)
            domain = root / "pessimistic_transaction"
            domain.mkdir()
            (domain / "first.sql").write_text("-- @session:id=1&user=sys:dump&password=synthetic-domain\nSELECT 1;\n")
            second = domain / "second.test"
            second.write_text("-- @session:id=2&user=sys:dump&password=synthetic-domain\nSELECT 2;\n")
            prepared = mo_regression_suite.domain_options(opts, case_root=root, binary=Path("mors"),
                                                           scope=domain.name, label="suite-001")
            self.assertEqual(prepared.fixture_user, "dump")
            self.assertTrue(prepared.fixture_password_from_session)
            self.assertEqual(session_fixture_password(domain, "dump", domain=True), "synthetic-domain")
            other = mo_regression_suite.domain_options(opts, case_root=root, binary=Path("mors"),
                                                        scope="optimizer", label="suite-002")
            self.assertEqual(other.fixture_user, "fixture")
            self.assertFalse(getattr(other, "fixture_password_from_session", False))
            second.write_text("-- @session:id=2&user=sys:dump&password=conflict\nSELECT 2;\n")
            with self.assertRaisesRegex(ValueError, "exactly one"):
                mo_regression_suite.domain_options(opts, case_root=root, binary=Path("mors"),
                                                   scope=domain.name, label="suite-001")

    def test_fixed_system_sessions_use_domain_fixtures_without_enabling_tenant_users(self):
        opts = argparse.Namespace(mo_source=Path("mo"), tester_source=Path("tester"), timeout=90)
        with TemporaryDirectory() as directory:
            root = Path(directory)
            fixtures = {"ddl": "dump", "git4data": "root", "join": "dump",
                        "optimistic": "dump", "security": "dump", "tenant": "root"}
            for scope, identity in fixtures.items():
                with self.subTest(scope=scope):
                    domain = root / scope
                    domain.mkdir()
                    username = identity if scope == "security" else f"sys:{identity}"
                    (domain / "case.sql").write_text(
                        f"-- @session:id=1&user={username}&password=synthetic-domain{{\nSELECT 1;\n"
                        "-- @session}\n"
                        f"-- @session:id=2&user=tenant:{identity}&password=synthetic-other{{\nSELECT 2;\n"
                    )
                    run = mo_regression_suite.domain_options(opts, case_root=root, binary=Path("mors"),
                                                             scope=scope, label="suite-001")
                    self.assertEqual(run.fixture_user, identity)
                    self.assertTrue(run.fixture_password_from_session)
                    self.assertTrue(run.domain_session_fixture)
                    self.assertEqual(session_fixture_password(domain, identity, domain=True), "synthetic-domain")
                    self.assertFalse(hasattr(run, "external_address"))
            domain = root / "snapshot"
            domain.mkdir()
            (domain / "case.sql").write_text(
                "-- @session:id=1&user=tenant:root&password=synthetic-domain{\nSELECT 1;\n"
            )
            opts = mo_regression_suite.domain_options(opts, case_root=root, binary=Path("mors"),
                                                      scope=domain.name, label="suite-002")
            self.assertEqual(opts.fixture_user, "fixture")
            self.assertFalse(getattr(opts, "domain_session_fixture", False))

    def test_suite_validates_comment_only_file_against_original_inputs_and_logs(self):
        with TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            domain = root / "testcase"
            domain.mkdir()
            notes, query = domain / "notes.sql", domain / "query.sql"
            notes.write_text("-- comment\n")
            query.write_text("SELECT 1;\n")
            options = argparse.Namespace(scope=domain.name, label="suite-000",
                                         transaction_isolation="REPEATABLE-READ")
            report = fixture_report(options, root)
            report["files"] = [dict(report["files"][0], file="cases/testcase/query.sql"),
                               dict.fromkeys(report["summary"], 0) | {"file": "cases/testcase/notes.sql"}]
            report["no_statement_files"] = ["testcase/notes.sql"]
            out = root / "target/mo-regression" / options.label
            out.mkdir(parents=True)
            log = ("INFO  Executor:85 - Start to execute the script file[cases/testcase/notes.sql] now\n"
                   "INFO  Executor:363 - The script file[cases/testcase/notes.sql] has been executed, "
                   "and cost: 0.007s, total:0, success:0, failed:0, ignored:0, abnoraml:0\n")
            report_text = "\n".join(
                f"[{entry['file']}] TOTAL : {entry['total']}, SUCCESS : {entry['success']}, "
                "FAILED : 0, IGNORED : 0, ABNORAML : 0"
                for entry in [dict(report["summary"], file="SUMMARY"), *report["files"]]) + "\n"
            args = (report, options, root, [notes, query], report["binary_sha256"])
            with patch.object(mo_regression_suite, "ROOT", root):
                (out / "report.txt").write_text(report_text)
                (out / "tester.log").write_text(log)
                mo_regression_suite.validate_run_report(*args)
                (out / "report.txt").write_text(report_text[:-1])
                with self.assertRaisesRegex(ValueError, "complete tester report"):
                    mo_regression_suite.validate_run_report(*args)
                (out / "report.txt").write_text(report_text)
                (out / "tester.log").write_text(log[:-1])
                with self.assertRaisesRegex(ValueError, "complete, successful"):
                    mo_regression_suite.validate_run_report(*args)
                (out / "tester.log").write_text(log)
                notes.write_text("SELECT 2;\n")
                report["case_result_sha256"] = case_result_digest(root, [notes, query])
                with self.assertRaisesRegex(ValueError, "complete, successful"):
                    mo_regression_suite.validate_run_report(*args)
                notes.write_text("-- comment\n")
                report["case_result_sha256"] = case_result_digest(root, [notes, query])
                report.update(status="failed", tester_exit_code=1)
                report["summary"].update(success=0, failed=1)
                report["files"][0].update(success=0, failed=1)
                (out / "report.txt").write_text(report_text.replace("SUCCESS : 1, FAILED : 0",
                                                                     "SUCCESS : 0, FAILED : 1"))
                (out / "tester.log").write_text(log +
                    "INFO  Tester:184 - The test report has been generated in files[report.txt,report.xml].\n"
                    "ERROR Tester:189 - The execution success rate is 0%, and less than config value 100%,this test fail.\n")
                mo_regression_suite.validate_run_report(*args)
                report["summary"].update(failed=0, abnormal=1)
                report["files"][0].update(failed=0, abnormal=1)
                report["unexecuted_files"] = ["cases/testcase/query.sql"]
                (out / "report.txt").write_text(report_text.replace("SUCCESS : 1, FAILED : 0, IGNORED : 0, ABNORAML : 0",
                                                                     "SUCCESS : 0, FAILED : 0, IGNORED : 0, ABNORAML : 1"))
                mo_regression_suite.validate_run_report(*args)
                report["unexecuted_files"] = []
                with self.assertRaisesRegex(ValueError, "complete zero-statement evidence"):
                    mo_regression_suite.validate_run_report(*args)
                report["unexecuted_files"] = ["cases/testcase/query.sql"]
                (out / "tester.log").write_text(log)
                with self.assertRaisesRegex(ValueError, "complete zero-statement evidence"):
                    mo_regression_suite.validate_run_report(*args)

    def test_suite_gates(self):
        samples = [
            ("valid", 0, None), ("empty", 1, "inventory is empty"),
            ("missing_result", 1, "expected results are missing"),
            ("missing_report", 1, "complete, successful"),
            ("only_ignored", 1, "complete, successful"),
            ("timeout", 1, "complete, successful"), ("error", 1, "fixture error"),
            ("wrong_hash", 1, "inputs differ"), ("changed_inputs", 1, "inventory changed"),
            ("duplicate_report", 1, "duplicate file"), ("exit_mismatch", 1, "exit code differs"),
            ("invalid_counts", 1, "invalid report counts"), ("sql_failure", 1, None),
        ]
        for mode, expected_rc, error in samples:
            with self.subTest(mode=mode), TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                cases = root / "mo/test/distributed/cases"
                cases.mkdir(parents=True)
                (root / "bin").mkdir()
                (root / "bin/mors").write_bytes(b"frozen")
                if mode != "empty":
                    (cases / "query.sql").write_text("SELECT 1;")
                if mode not in {"empty", "missing_result"}:
                    (cases / "query.result").write_text("1")
                args = argparse.Namespace(mo_source=root / "mo", tester_source=root / "tester",
                                          label="suite", jobs=1, timeout=5,
                                          transaction_isolation="READ-COMMITTED")
                reports = root / "target/mo-regression"

                def fake_run(options):
                    self.assertEqual(options.transaction_isolation, "READ-COMMITTED")
                    self.assertEqual(options.fixture_user, "fixture")
                    self.assertEqual(options.binary, reports / "suite/mors")
                    if mode == "error":
                        raise RuntimeError("fixture error")
                    skipped = mode == "only_ignored"
                    report = fixture_report(options, cases, success=int(not skipped), ignored=int(skipped))
                    if mode == "missing_report":
                        report.update(files=[], unreported_files=["query.sql"])
                    if mode == "timeout":
                        report["timed_out"] = True
                    if mode == "wrong_hash":
                        report["case_result_sha256"] = "wrong"
                    if mode == "changed_inputs":
                        (cases / "unplanned.sql").write_text("SELECT 2;")
                    if mode == "duplicate_report":
                        report["files"] *= 2
                    if mode == "invalid_counts":
                        report.update(status="failed", summary={})
                    if mode == "sql_failure":
                        report["status"] = "failed"
                        for counts in (report["summary"], report["files"][0]):
                            counts.update(success=0, failed=1)
                    out = reports / options.label
                    out.mkdir()
                    (out / "summary.json").write_text(json.dumps(report))
                    return int(mode in {"exit_mismatch", "sql_failure"})

                with patch.object(mo_regression_suite, "ROOT", root), \
                     patch.object(mo_regression_suite, "run", side_effect=fake_run) as called, \
                     patch("builtins.print"):
                    self.assertEqual(mo_regression_suite.suite(args), expected_rc)
                self.assertEqual(called.call_count, int(mode != "empty"))
                out = reports / "suite"
                summary = json.loads((out / "summary.json").read_text())
                domains = json.loads((out / "domains.json").read_text())
                files = json.loads((out / "files.json").read_text())
                self.assertEqual(summary["status"], "failed" if expected_rc else "passed")
                if error:
                    self.assertIn(error, json.dumps([summary["validation_errors"], domains]))
                if mode == "valid":
                    self.assertEqual(files[0]["status"], "passed")
                    self.assertEqual(summary["summary"]["success"], 1)
                if mode == "sql_failure":
                    self.assertEqual(files[0]["status"], "failed")
                    self.assertEqual(summary["blocked_domains"], [])


class ReportTests(unittest.TestCase):
    def test_local_fixture_upload_rejects_external_server(self):
        args = argparse.Namespace(mo_source=Path("."), tester_source=Path("."),
                                  external_address="127.0.0.1:16021", allow_local_infile=True)
        with self.assertRaisesRegex(ValueError, "disposable server"):
            run(args)

    def test_fixture_copy_is_private_and_rejects_existing_destination(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            source.mkdir()
            (source / "input.sql").write_text("SELECT 1;\n")
            copy = root / "copy"
            copy_fixture_tree(source, copy)
            (copy / "input.sql").write_text("changed\n")
            self.assertEqual((source / "input.sql").read_text(), "SELECT 1;\n")
            with self.assertRaises(FileExistsError):
                copy_fixture_tree(source, copy)
            self.assertEqual((copy / "input.sql").read_text(), "changed\n")

    def test_fixture_copy_falls_back_after_partial_clone(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            source.mkdir()
            (source / "input.sql").write_text("SELECT 1;\n")
            destination = root / "copy"

            def failed_copy(*args, **kwargs):
                destination.mkdir()
                (destination / "partial").write_text("partial")
                return Mock(returncode=1)

            with patch("mo_regression.sys.platform", "darwin"), \
                 patch("mo_regression.subprocess.run", side_effect=failed_copy):
                copy_fixture_tree(source, destination)
            self.assertEqual((destination / "input.sql").read_text(), "SELECT 1;\n")
            self.assertFalse((destination / "partial").exists())
            self.assertEqual((source / "input.sql").read_text(), "SELECT 1;\n")

    def test_session_fixture_is_explicit_single_identity_and_unambiguous(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            case = root / "case.sql"
            case.write_text("-- @session:id=1&user=sys:root&password=synthetic-1\n"
                            "-- @session:id=2&user=root&password=synthetic-1{\n"
                            "-- @session:id=3&user=tenant:root&password=unrelated\n")
            self.assertEqual(session_fixture_password(case, "root"), "synthetic-1")
            for selection, user in [(root, "root"), (case, "fixture"), (case, "dump")]:
                with self.subTest(selection=selection, user=user), self.assertRaises(ValueError):
                    session_fixture_password(selection, user)
            case.write_text(case.read_text() + "-- @session:user=root&password=synthetic-2\n")
            with self.assertRaisesRegex(ValueError, "exactly one"):
                session_fixture_password(case, "root")
            case.write_text("-- @session:user=sys:dump&password=bad value\n")
            with self.assertRaisesRegex(ValueError, "unsupported characters"):
                session_fixture_password(case, "dump")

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

    def test_domain_timeout_preserves_diagnostic_progress_without_passing(self):
        log = ("INFO Executor:85 - Start to execute the script file[cases/vector/a.sql] now\n"
               "INFO Executor:363 - The script file[cases/vector/a.sql] has been executed, "
               "and cost: 0.01s, total:3, success:2, failed:0, ignored:1, abnoraml:0\n"
               "INFO Executor:85 - Start to execute the script file[cases/vector/b.sql] now\n"
               "INFO Executor:363 - The script file[cases/vector/b.sql] has been executed, "
               "and cost: 5.0s, total:3, success:1, failed:0, ignored:0, abnoraml:0\n"
               "INFO Executor:85 - Start to execute the script file[cases/vector/c.sql] now\n"
               "INFO Executor:363 - The script file[cases/vector/c.sql] has been executed, "
               "and cost: 6.0s, total:1, success:1, failed:")
        expected = ["vector/a.sql", "vector/b.sql", "vector/c.sql"]
        result = assess([], expected, True, 143, tester_log=log)
        self.assertEqual(result["status"], "blocked")
        self.assertIsNone(result["summary"])
        self.assertEqual(result["unreported_files"], expected)
        self.assertEqual(result["files"], [])
        self.assertEqual(result["completed_before_timeout"], {
            "vector/a.sql": dict(total=3, success=2, failed=0, ignored=1, abnormal=0),
        })
        outcomes = file_outcomes([dict(file=name) for name in expected],
                                 [dict(result, evidence="domain", timed_out=True)])
        self.assertEqual(outcomes[0]["status"], "unexecuted")
        self.assertEqual(outcomes[0]["completed_before_timeout"]["success"], 2)
        self.assertNotIn("counts", outcomes[0])
        self.assertNotIn("completed_before_timeout", outcomes[1])
        self.assertNotIn("completed_before_timeout", outcomes[2])
        result = assess([], expected, False, 1, tester_log=log)
        self.assertNotIn("completed_before_timeout", result)

    def test_only_completed_comment_files_are_classified_as_no_statements(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            notes, query, directive, active = [root / name for name in
                                                ("notes.sql", "query.sql", "directive.sql", "active.sql")]
            notes.write_text(" -- ordinary comment\n\n\t--\n-- SELECT 2;\n")
            query.write_text("SELECT 1;\n")
            directive.write_text("-- \t @skip:issue\n")
            active.write_text("/*! SELECT 2 */;\n")
            completion = ("INFO  Executor:85 - Start to execute the script file[cases/notes.sql] now\n"
                          "INFO  Executor:363 - The script file[cases/notes.sql] has been executed, "
                          "and cost: 0.007s, total:0, success:0, failed:0, ignored:0, abnoraml:0\n")
            entries = parse_report("\n".join(
                f"[{name}] TOTAL : {count}, SUCCESS : {count}, FAILED : 0, IGNORED : 0, ABNORAML : 0"
                for name, count in [("SUMMARY", 1), ("cases/query.sql", 1), ("cases/notes.sql", 0)]))
            expected = ["query.sql", "notes.sql"]
            candidates = comment_only_files(root, [notes, query, directive, active])
            self.assertEqual(candidates, {"notes.sql"})
            outcome = assess(entries, expected, False, 0, tester_log=completion, comment_only=candidates)
            self.assertEqual(outcome["no_statement_files"], ["notes.sql"])
            self.assertEqual(outcome["status"], "passed")
            self.assertEqual(outcome["summary"]["success"], 1)
            self.assertEqual(file_outcomes([{"file": name} for name in expected],
                                          [dict(outcome, evidence="fixture")])[1]["status"], "no_statements")
            for bad_entries, bad_log, timed_out, rc, allowed in (
                    (entries[:-1], completion, False, 0, candidates),
                    (entries, completion[:-1], False, 0, candidates),
                    (entries, completion * 2, False, 0, candidates),
                    (entries, completion + completion.splitlines(keepends=True)[-1], False, 0, candidates),
                    (entries, completion, True, -15, candidates),
                    (entries, completion, False, 1, candidates),
                    (entries, completion, False, 0, set())):
                with self.subTest(log=bad_log, timed_out=timed_out, rc=rc, allowed=allowed):
                    blocked = assess(bad_entries, expected, timed_out, rc,
                                     tester_log=bad_log, comment_only=allowed)
                    self.assertEqual(blocked["status"], "blocked")
                    self.assertEqual(blocked["no_statement_files"], [])
            all_empty = assess([dict(entries[-1], file="SUMMARY"), entries[-1]], ["notes.sql"],
                               False, 0, tester_log=completion, comment_only=candidates)
            self.assertEqual(all_empty["status"], "blocked")
            self.assertEqual(all_empty["no_statement_files"], ["notes.sql"])

    def test_failed_comparison_classifies_only_proven_empty_files(self):
        expected = ["query.sql", "notes.sql"]
        entries = parse_report(
            "[SUMMARY] TOTAL : 1, SUCCESS : 0, FAILED : 1, IGNORED : 0, ABNORAML : 0\n"
            "[cases/query.sql] TOTAL : 1, SUCCESS : 0, FAILED : 1, IGNORED : 0, ABNORAML : 0\n"
            "[cases/notes.sql] TOTAL : 0, SUCCESS : 0, FAILED : 0, IGNORED : 0, ABNORAML : 0\n")
        log = ("INFO  Executor:85 - Start to execute the script file[cases/notes.sql] now\n"
               "INFO  Executor:363 - The script file[cases/notes.sql] has been executed, "
               "and cost: 0.0s, total:0, success:0, failed:0, ignored:0, abnoraml:0\n"
               "INFO  Tester:184 - The test report has been generated in files[report.txt,report.xml].\n"
               "ERROR Tester:189 - The execution success rate is 0%, and less than config value 100%,this test fail.\n")
        result = assess(entries, expected, False, 1, tester_log=log, comment_only={"notes.sql"})
        self.assertEqual(result["status"], "failed")
        self.assertEqual(result["no_statement_files"], ["notes.sql"])
        self.assertEqual(result["unexecuted_files"], [])
        self.assertEqual(result["summary"], entries[0])
        for report, evidence in ((entries, log[:log.index("INFO  Tester")]),
                                 (entries, log[:-1]), (entries, log + "Exception\n"),
                                 ([entries[0], entries[-1]], log), (entries + entries[-1:], log)):
            with self.subTest(report=report, evidence=evidence):
                self.assertEqual(assess(report, expected, False, 1, tester_log=evidence,
                                        comment_only={"notes.sql"})["no_statement_files"], [])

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


class MixedReportTests(unittest.TestCase):
    def test_isolated_selection_and_resume_reject_bad_records(self):
        files = [dict(file="b.sql", counts=dict(failed=2, abnormal=1)),
                 dict(file="a.sql", counts=dict(failed=0, abnormal=2)),
                 dict(file="c.sql", counts=dict(failed=3, abnormal=0))]
        selected = selected_files(files)
        self.assertEqual(selected, ["a.sql", "b.sql"])
        self.assertEqual(validate_records([dict(scope="a.sql")], selected), {"a.sql"})
        with self.assertRaisesRegex(ValueError, "duplicate"):
            validate_records([dict(scope="a.sql"), dict(scope="a.sql")], selected)
        with self.assertRaisesRegex(ValueError, "unexpected"):
            validate_records([dict(scope="c.sql")], selected)

    def test_isolated_resume_reuses_completed_report_and_checks_inputs(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            cases = root / "mo/test/distributed/cases"
            cases.mkdir(parents=True)
            (cases / "a.sql").write_text("SELECT 1;")
            (cases / "a.result").write_text("1")
            suite = root / "target/mo-regression/suite"
            suite.mkdir(parents=True)
            binary = suite / "mors"
            binary.write_bytes(b"frozen")
            cases_inventory = inventory(cases)
            (suite / "inventory.json").write_text(json.dumps(cases_inventory))
            (suite / "files.json").write_text(json.dumps([
                dict(cases_inventory[0], counts=dict(abnormal=1))]))
            (suite / "summary.json").write_text(json.dumps(dict(
                binary_sha256=hashlib.sha256(b"frozen").hexdigest(), transaction_isolation="READ-COMMITTED")))
            args = argparse.Namespace(mo_source=root / "mo", tester_source=root / "tester",
                                      suite_label="suite", label="isolated", jobs=1, timeout=300)

            def fake_run(options):
                self.assertEqual(options.transaction_isolation, "READ-COMMITTED")
                self.assertEqual(options.binary, binary)
                result = root / "target/mo-regression" / options.label
                result.mkdir()
                report = fixture_report(options, cases, success=0, abnormal=1)
                report.update(status="failed", timed_out=options.label.startswith("isolated-"))
                (result / "summary.json").write_text(json.dumps(report))
                return 1

            with patch.object(mo_regression_isolate, "ROOT", root), \
                 patch.object(mo_regression_isolate, "run", side_effect=fake_run) as run_mock, \
                 patch("builtins.print"):
                self.assertEqual(mo_regression_isolate.isolate(args), 1)
                self.assertEqual(mo_regression_isolate.isolate(args), 1)
                self.assertEqual(run_mock.call_count, 1)
                saved = root / "target/mo-regression/isolated/records.json"
                original = saved.read_text()
                forged = json.loads(original)
                forged[0].update(status="passed", timed_out=False)
                saved.write_text(json.dumps(forged))
                with self.assertRaisesRegex(ValueError, "differs from its child report"):
                    mo_regression_isolate.isolate(args)
                saved.write_text(original)
                args.label = "mismatch"

                def mismatch(options):
                    rc = fake_run(options)
                    path = root / "target/mo-regression" / options.label / "summary.json"
                    report = json.loads(path.read_text())
                    for counts in (report["summary"], report["files"][0]):
                        counts.update(abnormal=0, failed=1)
                    path.write_text(json.dumps(report))
                    return rc

                run_mock.side_effect = mismatch
                self.assertEqual(mo_regression_isolate.isolate(args), 0)
                args.label = "empty"
                (suite / "files.json").write_text(json.dumps(cases_inventory))
                self.assertEqual(mo_regression_isolate.isolate(args), 1)
                self.assertEqual(run_mock.call_count, 2)
                (cases / "a.result").write_text("changed")
                with self.assertRaisesRegex(ValueError, "inventory"):
                    mo_regression_isolate.isolate(args)

    def test_mixed_report_rejects_different_transaction_isolation(self):
        with TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            cases = root / "mo/test/distributed/cases"
            cases.mkdir(parents=True)
            (cases / "a.sql").write_text("SELECT 1;")
            (cases / "a.result").write_text("1")
            suite, isolated = root / "suite", root / "isolated"
            suite.mkdir()
            isolated.mkdir()
            (suite / "mors").write_bytes(b"frozen")
            options = argparse.Namespace(scope="a.sql", transaction_isolation="READ-COMMITTED")
            report = dict(fixture_report(options, cases), evidence="domain")
            files = inventory(cases)
            for path, data in ((suite / "inventory.json", files), (suite / "domains.json", [report]),
                               (suite / "files.json", file_outcomes(files, [report])),
                               (suite / "summary.json", dict(report, orphan_results=[])),
                               (isolated / "records.json", [])):
                path.write_text(json.dumps(data))
            self.assertEqual(build_report(suite, isolated, cases, root)["transaction_isolation"],
                             "READ-COMMITTED")
            (suite / "domains.json").write_text(json.dumps([dict(report, transaction_isolation="REPEATABLE-READ")]))
            with self.assertRaisesRegex(ValueError, "transaction isolation differs"):
                build_report(suite, isolated, cases, root)

    def test_scope_digest_detects_changed_results(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "cases").mkdir()
            (root / "cases" / "a.sql").write_text("SELECT 1;")
            result = root / "cases" / "a.result"
            result.write_text("1")
            count, first = scope_digest(root, "cases")
            self.assertEqual(count, 1)
            self.assertEqual(scope_digest(root, "cases/a.sql"), (1, first))
            result.write_text("2")
            self.assertNotEqual(scope_digest(root, "cases")[1], first)
            with self.assertRaises(ValueError):
                scope_digest(root, "../")

    def test_incomplete_reruns_and_failed_start_are_not_passes(self):
        cases = [dict(file=name, case_sha256="case", result_sha256="result")
                 for name in ("a.sql", "b.sql", "c.sql")]
        counts = dict(total=2, success=0, failed=0, ignored=0, abnormal=2)
        domain = [dict(case, status="abnormal", infrastructure_blocked=False,
                       counts=dict(counts), evidence="domain") for case in cases]
        record = dict(scope="a.sql", evidence="rerun", error="bind failed", files=[])
        original, mixed, pending = merge(cases, domain, [record])
        self.assertEqual(pending, ["b.sql", "c.sql"])
        self.assertEqual(original["a.sql"]["status"], "abnormal")
        self.assertEqual(mixed["a.sql"]["status"], "unexecuted")
        self.assertTrue(mixed["a.sql"]["infrastructure_blocked"])
        self.assertEqual(mixed["a.sql"]["reason"], "bind failed")
        self.assertEqual(summarize(mixed.values())["files_with_abnormal"], 2)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            merge(cases, domain, [record, record])
        with self.assertRaisesRegex(ValueError, "unexpected"):
            merge(cases, domain, [dict(record, scope="other.sql")])

    def test_ddl_clusters_only_count_the_selected_file_report(self):
        def block(name, sql, actual):
            return (f"[ERROR]\n[SCRIPT   FILE]: cases/{name}\n[ROW    NUMBER]: 3\n"
                    f"[SQL STATEMENT]: {sql}\n[EXPECT RESULT]:\nnull\n"
                    f"[ACTUAL RESULT]:\n{actual}\n\n")
        with TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "domain").mkdir()
            (root / "isolated").mkdir()
            (root / "domain" / "error.txt").write_text(
                block("a.sql", "CREATE TABLE t (x INT DEFAULT 1)", "column option is not implemented")
                + block("b.sql", "CREATE TABLE t (x DATETIME)", "type DATETIME is not implemented"))
            (root / "isolated" / "error.txt").write_text(
                block("b.sql", "ALTER TABLE t ADD x DATETIME", "type DATETIME is not implemented"))
            clusters = ddl_clusters({"a.sql": dict(evidence="domain"),
                                     "b.sql": dict(evidence="isolated")}, root)
            self.assertEqual({c["actual"]: (c["statements"], c["files"]) for c in clusters}, {
                "column option is not implemented": (1, 1),
                "column option is not implemented; DDL text contains DEFAULT": (1, 1),
                "type DATETIME is not implemented": (1, 1),
                "type DATETIME with any declared precision is not implemented": (1, 1),
            })


if __name__ == "__main__":
    unittest.main()
