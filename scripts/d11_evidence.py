"""Run D-11 wire probes, or verify the complete before/after evidence set."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BINARIES = {
    "before": "2ef741e571b1b2ae9aea161addddbec0f7321b5fee44717c3e25b6428e9937e2",
    "after": "bfb0bb25f9cfcba629453d414b1b73ab0ddaf7779caeac94afb418fbb928a989",
}
PROBES = {
    "wire-before": ("wire", "before"), "wire-after": ("wire", "after"),
    "bind-after": ("bind", "after"), "retry-before": ("retry", "before"),
    "retry": ("retry", "after"), "concurrent": ("concurrent", "after"),
    "disconnect": ("disconnect", "after"), "cancel": ("cancel", "after"),
}


def require(condition, context):
    if not condition:
        raise ValueError(context)


def digest(path):
    with path.open("rb") as src:
        return hashlib.file_digest(src, "sha256").hexdigest()


def run_client(root, name, mode, side):
    from mo_regression import wait_for_server

    binary = root / f"mors-{side}"
    require(digest(binary) == BINARIES[side], binary)
    with tempfile.TemporaryDirectory() as tmp, (root / f"{name}.log").open("x") as log:
        env = dict(os.environ, MORS_PASSWORD=secrets.token_hex(16), SIDE=side)
        for step in ("init", "restart"):
            path = root / f"{name}-{step}.server"
            with path.open("x") as out:
                server = subprocess.Popen(
                    [binary, "serve", "--data", tmp + "/data", "--listen", "127.0.0.1:0",
                     "--user", "fixture", "--transaction-isolation", "REPEATABLE-READ"],
                    env=env, stdout=out, stderr=out)
                try:
                    port = wait_for_server(server, path)
                    result = subprocess.run([root / "probe", mode, step], timeout=40,
                                            env=dict(env, ADDR=f"127.0.0.1:{port}"),
                                            stdout=log, stderr=subprocess.STDOUT)
                    print(step, "exit", result.returncode, file=log, flush=True)
                finally:
                    server.terminate()
                    try:
                        rc = server.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        server.kill()
                        server.wait()
                        raise
                    print("server exit", rc, file=log, flush=True)
                    require(rc == 0, path)
                if result.returncode != int(name == "wire-before"):
                    return result.returncode or 1
    return result.returncode


def run_probes(root):
    for name, (mode, side) in PROBES.items():
        code = 1
        with (root / f"{name}.exit").open("x") as out:
            try:
                code = run_client(root, name, mode, side)
            finally:
                print(code, file=out)
        print(name, code, flush=True)
        check_probe(root, name)


def evidence(root, name, code=0):
    path = root / name
    require(path.with_suffix(".exit").read_text().splitlines() == [str(code)], path)
    log = path.with_suffix(".log").read_text()
    require(log.strip() and not re.search(r"(?im)panic:|fatal error:|^Traceback |^goroutine \d+ \[", log), path)
    if not name.endswith("-before") or code != 101:
        require("panicked at" not in log, path)
    return log


def check_wire(name, init, restart):
    old = name == "wire-before"
    original, changed = "3,NULL|1,1|2,10", "3,NULL|4,2|1,14"
    a, b = ("1,1|2,10", "4,2|1,14") if old else (original, changed)
    rows = [original, original, "1,1" if old else a, "1", original, a, "1|2",
            "error 20101/HY000", a, b, a, a, b, a, a, b, "4|1"]
    for lines, values, count in [(init, rows, 10), (restart, [b, "4|1"], 1)]:
        results = []
        for v in values:
            meta = "" if v.startswith("error") else " id/3/32896/63/32/0"
            if "," in v:
                meta += " d/5/0/63/53/0"
            results.append("text=sql=binary " + v + meta)
        require([s for s in lines if s.startswith("text=")] == results, name)
        for marker in ("query SELECT", "ok PREPARE p FROM", "ok DEALLOCATE PREPARE p"):
            require(sum(s.startswith(marker) for s in lines) == len(values), marker)
        require(sum("SET @v=" in s for s in lines) == (len(values) if name == "bind-after" else 0), name)
        mismatches = count if old else 0
        require(lines[-1] == f"mismatches {mismatches}" and
                sum(s.startswith("MISMATCH") for s in lines) == mismatches, name)


DIRECT = "l2_distance(v,'[0]')"
ROUND = f"round({DIRECT},1)"


def rows(ids):
    return [f"rows {ROUND} [3 {ids}]", f"rows {DIRECT} [{ids}]"]


def check_race(mode, init, restart):
    first, dirty = rows("1 2"), rows("2 1")
    start = ["ok USE race", "ok SET lock_wait_timeout=2", "ok BEGIN"]
    update = "ok UPDATE t SET v='[30]' WHERE id=1"
    expected = first.copy()
    if mode in ("cancel", "disconnect"):
        final = first
        expected.append("ok SET lock_wait_timeout=2")
        for key in [ROUND, DIRECT]:
            expected += ["ok USE race", "ok BEGIN", update, *dirty, "ok BEGIN", *first,
                         f"interrupted {key}",
                         "expected 1235/0A000 native write requires a current REPEATABLE READ snapshot",
                         "ok ROLLBACK", "ok BEGIN", "ok UPDATE t SET v='[40]' WHERE id=1",
                         "released", *dirty, "ok ROLLBACK", *first]
        for i, line in enumerate(init):
            if line.startswith("reacquired_ns "):
                require(0 < int(line.split(" ", 1)[1]) <= 2_000_000_000, line)
                init[i] = "released"
    else:
        expected += start * 2 + [update,
            "expected 1205/HY000 Lock wait timeout exceeded; try restarting transaction",
            "ok ROLLBACK", *dirty, *first]
        if mode == "retry":
            expected += ["ok COMMIT", *dirty]
            final = rows("4 2 1")
        else:
            expected += ["ok ROLLBACK", *first]
            final = rows("1 4 2")
        expected += ["ok BEGIN", "ok INSERT INTO t VALUES(4,'[5]')", "ok COMMIT"]
    setup = ["ok CREATE DATABASE race", "ok USE race",
             "ok CREATE TABLE t(id INT PRIMARY KEY,v VECF32(1), KEY vi USING ivfflat(v) LISTS=2)",
             "ok INSERT INTO t VALUES (1,'[1]'),(2,'[10]'),(3,NULL)"]
    require(init == setup + expected + final, f"{mode} transaction sequence")
    require(restart == ["ok USE race", *final], f"{mode} restart")


def check_probe(root, name):
    mode, side = PROBES[name]
    code = int(name == "wire-before")
    lines = evidence(root, name, code).splitlines()
    for stage in ("init", "restart"):
        server = (root / f"{name}-{stage}.server").read_text()
        require("listening on 127.0.0.1:" in server and "panic:" not in server, name)
    split = lines.index(f"probe {mode} {side} restart")
    require(lines[0] == f"probe {mode} {side} init" and
            lines[split-2:split] == [f"init exit {code}", "server exit 0"] and
            lines[-2:] == [f"restart exit {code}", "server exit 0"] and
            sum(" exit " in s for s in lines) == 4, name)
    init, restart = lines[1:split-2], lines[split+1:-2]
    if mode in ("wire", "bind"):
        check_wire(name, init, restart)
    else:
        check_race(mode, init, restart)


SCOPES = {
    "vector/vector_ivf.sql": (18, 0, 1),
    "vector/vector_ivf_f64.sql": (18, 0, 1),
    "vector/vector_ivfflat_committed_search.sql": (33, 0, 0),
    "vector/vector_ivfflat_inmem_search.sql": (9, 0, 0),
    "vector/vector_ivf_pre_bloomfilter.sql": (33, 0, 0),
    "vector/vector_ivf_mode.sql": (63, 24, 0),
    "metadata/information_schema_statistics.sql": (32, 0, 0),
}
PIN = "f964de9bf3494da9afed7e001f0b44ba23b6f8eb"


def check_replays(root):
    for scope, (passed, failed, ignored) in SCOPES.items():
        pair = []
        for side, binary in BINARIES.items():
            label = f"d11-{side}-{Path(scope).stem}"
            folder = root.parent / "mo-regression" / label
            code = int(bool(failed))
            log = evidence(root, label, code)
            data = json.loads((folder / "summary.json").read_text())
            reported, destination = log.split("\nEvidence: ")
            require(destination.rstrip().endswith("/" + label) and
                    all(data[k] == v for k, v in json.loads(reported).items() if not k.endswith("_count")), label)
            require(data["binary_sha256"] == binary and data["mo_revision"] == PIN and
                    data["transaction_isolation"] == "REPEATABLE-READ" and data["fixture_user"] == "fixture"
                    and data["metadata_compared"] and data["case_files"] == 1 and data["scope"] == scope
                    and data["status"] == ("failed" if failed else "passed")
                    and data["tester_exit_code"] == code, label)
            require(not any(data[k] for k in ("infrastructure_errors", "timed_out", "unexecuted_files",
                    "unreported_files", "upstream_skipped_files", "result_parser_diagnostics")), label)
            counts = dict(total=passed + failed + ignored, success=passed, failed=failed, ignored=ignored, abnormal=0)
            require(data["summary"] == dict(file="SUMMARY", **counts) and
                    data["files"] == [dict(file="cases/" + scope, **counts)], label)
            ok, errors = (folder / "success.txt").read_bytes(), (folder / "error.txt").read_bytes()
            require(len(ok.splitlines()) == passed and errors.count(b"[ERROR]\n") == failed, label)
            if failed:
                numbers = re.findall(rb"\[ROW    NUMBER\]: (\d+)", errors)
                expected_rows = [15, 16, 17, 36, 39, 42, 45, 60, 63, 66, 81, 84, 257, 271, 285,
                                 298, 312, 332, 352, 367, 381, 395, 415, 429]
                require(list(map(int, numbers)) == expected_rows and
                        errors.count(b"BY RANK currently requires one base table") == 12 and
                        errors.count(b"nested or multiple BY RANK clauses are not implemented") == 12, label)
            else:
                require(not errors, label)
            pair.append((ok, errors, data["case_result_sha256"], data["tester_revision"],
                         data["tester_diff_sha256"], data["tester_classes_and_jars_sha256"]))
        require(pair[0] == pair[1], scope)
        print(scope, counts, "unchanged")


def check_rust(root):
    require(evidence(root, "focused").splitlines() == [
        "route-before 101", "integration-before 101", "route-after 0", "integration-after 0",
        "related-lib 0", "related 0"], "focused")
    for prefix, test, actual, expected in (
        ("route", "execute::route_tests::derived_topk_probes_only_when_executed", "[[Int(2)]]", "[[Int(3)]]"),
        ("integration", "ivfflat::rounded_distance_keeps_sql_order_and_nulls_across_probes_and_snapshots",
         "[[Int(1), Float(1.0)]]", "[[Int(3), Null], [Int(1), Float(1.0)], [Int(2), Float(10.0)]]"),
    ):
        before = evidence(root, prefix + "-before", 101)
        after = evidence(root, prefix + "-after")
        require(f"test {test} ... FAILED" in before and "test result: FAILED. 0 passed; 1 failed;" in before
                and f"left: {actual}\n right: {expected}" in before, prefix + " before")
        require(f"test {test} ... ok" in after and "test result: ok. 1 passed; 0 failed;" in after, prefix + " after")
    lib = evidence(root, "related-lib")
    require("6 passed; 0 failed; 1 ignored" in lib and
            "ivfflat_recovers_entries_centroids_and_catalog_after_faults ... ok" in lib, "related-lib")
    related = evidence(root, "related")
    require("24 passed; 0 failed; 0 ignored" in related and
            len(set(re.findall(r"^test ivfflat::(\w+) \.\.\. ok$", related, re.M))) == 18, "related")


def audit(root):
    for side, sha in BINARIES.items():
        require(digest(root / f"mors-{side}") == sha, side)
    require(evidence(root, "probes").splitlines() ==
            [f"{name} {int(name == 'wire-before')}" for name in PROBES], "probes")
    for name in PROBES:
        check_probe(root, name)
        print(name, "verified")
    check_rust(root)
    check_replays(root)
    fixed = evidence(root, "fixed")
    require(fixed.startswith("88643898496380bec6fccc4c8883604b63307d2192b0b72104ad14a1e7de99ee ") and
            "Git commit ID: " + PIN in fixed and fixed.endswith("mismatches 0\n") and "MISMATCH" not in fixed,
            "fixed MO")
    for entry in ("text", "sql", "binary"):
        require(fixed.count(entry + " 3,NULL|1,1|2,10 id/3/0/63/32/0 d/5/0/63/53/0") == 3, entry)
    checks = {
        "tester": ["metadata width regression passed", "built-in database cleanup regression passed"],
        "audit-tests": ["Ran 4 tests", "\nOK"],
        "inventory": ["Wrote docs/code-size-report.md", "language boundaries checked"],
        "diff": ["git diff --check OK", "git diff --cached --check OK"],
        "check-docker": ["cargo clippy", "cargo test --workspace", "17 passed; 0 failed; 1 ignored",
                         "898 passed; 0 failed; 38 ignored", "1172 passed; 0 failed; 1 ignored",
                         "go test", "-race", "go vet", '"kernel_version":"0.0.1"'],
    }
    for name, markers in checks.items():
        log = evidence(root, name)
        require(all(m in log for m in markers), name)
    for name in ("probe", "fixed"):
        require((root / f"{name}-build.exit").read_text().splitlines() == ["0"] and
                not (root / f"{name}-build.log").read_text().strip() and
                (root / name).stat().st_size > 0, name + " build")
    names = set(PROBES) | set(checks) | {"probes", "focused", "related", "related-lib", "fixed", "fixed-build", "probe-build"}
    for side in BINARIES:
        names.update((f"route-{side}", f"integration-{side}"))
        names.update(f"d11-{side}-{Path(scope).stem}" for scope in SCOPES)
    extra = {p.stem for p in root.glob("*.exit")} - names - {"audit"}
    require(not extra, f"unreviewed exit records: {sorted(extra)}")
    print("D-11 evidence verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT / "target/d11")
    parser.add_argument("--run-probes", action="store_true", help="create wire logs in a fresh evidence directory")
    args = parser.parse_args()
    try:
        if args.run_probes:
            run_probes(args.root)
        else:
            audit(args.root)
    except (ValueError, OSError, KeyError, IndexError) as exc:
        sys.exit(f"D-11 evidence rejected: {exc}")
