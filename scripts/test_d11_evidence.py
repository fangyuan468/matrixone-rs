import tempfile
import unittest
from pathlib import Path

from scripts import d11_evidence as audit


class EvidenceTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_exit_required_even_with_success_log(self):
        (self.root / "cancel.log").write_text("restart exit 0\n")
        path = self.root / "cancel.exit"
        with self.assertRaises(FileNotFoundError):
            audit.evidence(self.root, "cancel")
        for value in ("", "2", "0\n2", "0\n0"):
            path.write_text(value)
            with self.assertRaises(ValueError):
                audit.evidence(self.root, "cancel")
        path.write_text("0\n")
        (self.root / "cancel.log").write_text("panic: ERROR 1235\nrestart exit 0\n")
        with self.assertRaises(ValueError):
            audit.evidence(self.root, "cancel")

    def test_expected_failure_cannot_be_a_panic(self):
        (self.root / "wire-before.exit").write_text("1\n")
        (self.root / "wire-before.log").write_text("panic: closed\n")
        with self.assertRaises(ValueError):
            audit.evidence(self.root, "wire-before", 1)

    def test_compilation_error_is_not_a_regression_reproduction(self):
        (self.root / "focused.exit").write_text("0")
        (self.root / "focused.log").write_text(
            "route-before 101\nintegration-before 101\nroute-after 0\nintegration-after 0\nrelated-lib 0\nrelated 0\n")
        for side, code in (("before", "101"), ("after", "0")):
            (self.root / f"route-{side}.exit").write_text(code)
            (self.root / f"route-{side}.log").write_text("error: could not compile\n")
        with self.assertRaisesRegex(ValueError, "route before"):
            audit.check_rust(self.root)

    def test_transactions_require_exact_error_cleanup_and_restart(self):
        before, dirty, final = audit.rows("1 2"), audit.rows("2 1"), audit.rows("1 4 2")
        setup = ["ok CREATE DATABASE race", "ok USE race",
                 "ok CREATE TABLE t(id INT PRIMARY KEY,v VECF32(1), KEY vi USING ivfflat(v) LISTS=2)",
                 "ok INSERT INTO t VALUES (1,'[1]'),(2,'[10]'),(3,NULL)", *before]
        update = "ok UPDATE t SET v='[30]' WHERE id=1"
        concurrent = ["ok USE race", "ok SET lock_wait_timeout=2", "ok BEGIN"] * 2 + [
            update, "expected 1205/HY000 Lock wait timeout exceeded; try restarting transaction",
            "ok ROLLBACK", *dirty, *before, "ok ROLLBACK", *before, "ok BEGIN",
            "ok INSERT INTO t VALUES(4,'[5]')", "ok COMMIT", *final]
        cancel = ["ok SET lock_wait_timeout=2"]
        for key in (audit.ROUND, audit.DIRECT):
            cancel += ["ok USE race", "ok BEGIN", update, *dirty, "ok BEGIN", *before, f"interrupted {key}",
                       "expected 1235/0A000 native write requires a current REPEATABLE READ snapshot",
                       "ok ROLLBACK", "ok BEGIN", "ok UPDATE t SET v='[40]' WHERE id=1", "reacquired_ns 5000",
                       *dirty, "ok ROLLBACK", *before]
        for mode, events, result in [("concurrent", concurrent, final), ("cancel", cancel + before, before)]:
            log = "\n".join([f"probe {mode} after init", *setup, *events, "init exit 0", "server exit 0",
                             f"probe {mode} after restart", "ok USE race", *result, "restart exit 0", "server exit 0"])
            for stage in ("init", "restart"):
                (self.root / f"{mode}-{stage}.server").write_text("listening on 127.0.0.1:1234")
            (self.root / f"{mode}.exit").write_text("0")
            path = self.root / f"{mode}.log"
            path.write_text(log)
            audit.check_probe(self.root, mode)
            for old, new in [("ok ROLLBACK", ""), ("restart exit 0", "restart exit 2"),
                             ("server exit 0", "server exit 2"), ("expected ", "unexpected "),
                             ("1235/0A000", "1235/HY000"), ("1205/HY000", "1205/0A000"),
                             ("reacquired_ns 5000", "reacquired_ns 2000000001"),
                             ("ok INSERT INTO t VALUES(4,'[5]')", ""), (result[0], "wrong rows")]:
                if old in log:
                    path.write_text(log.replace(old, new))
                    with self.subTest(mode=mode, old=old), self.assertRaises(ValueError):
                        audit.check_probe(self.root, mode)
