#!/usr/bin/env python3
"""Exercise a disposable mors with Connector/J, optionally comparing a fresh local MO image."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
PASSWORD = "synthetic-autocommit-only"


def java(classpath, main, args, password, timeout=100):
    return subprocess.run(
        ["java", "-Xmx128m", "-XX:ActiveProcessorCount=1", "-cp", classpath, main, *args],
        env=dict(os.environ, PROBE_PASSWORD=password), text=True, capture_output=True, timeout=timeout,
    )


def probe(classpath, port, user, password):
    result = java(classpath, "AutocommitProbe", [str(port), user], password)
    if result.returncode:
        raise RuntimeError("JDBC probe failed: " + result.stderr[-3000:])
    return json.loads(result.stdout)


def run_mors(binary, classpath, client=probe):
    with tempfile.TemporaryDirectory(prefix="mors-autocommit-") as temporary:
        path = Path(temporary)
        log_path = path / "server.log"
        with log_path.open("w") as log:
            server = subprocess.Popen(
                [str(binary), "serve", "--data", str(path / "data"), "--listen", "127.0.0.1:0", "--user", "fixture"],
                env=dict(os.environ, MORS_PASSWORD=PASSWORD), stdout=subprocess.DEVNULL, stderr=log,
                start_new_session=True,
            )
            try:
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline:
                    port = re.search(r"127\.0\.0\.1:(\d+)", log_path.read_text())
                    if port:
                        return client(classpath, port.group(1), "fixture", PASSWORD)
                    if server.poll() is not None:
                        raise RuntimeError("disposable mors exited before accepting connections")
                    time.sleep(0.02)
                raise RuntimeError("disposable mors did not start within 15 seconds")
            finally:
                if server.poll() is None:
                    os.killpg(server.pid, signal.SIGTERM)
                    try:
                        server.wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        os.killpg(server.pid, signal.SIGKILL)
                        server.wait()


def run_reference(image, source, classpath, client=probe):
    # Read only the public bootstrap value from the supplied open-source tree.
    auth = (source / "pkg/frontend/authenticate.go").read_text()
    match = re.search(r'rootPassword\s*=\s*"([^"]+)"', auth)
    if not match:
        raise ValueError("bootstrap password constant not found in the supplied MO source")
    password = match.group(1)
    name = "mors-auto-probe-" + uuid.uuid4().hex[:12]
    try:
        subprocess.run(
            ["docker", "run", "-d", "--rm", "--name", name, "--memory=2g", "--memory-swap=2g",
             "--cpus=1", "-p", "127.0.0.1::6001", "--pull=never", image],
            check=True, capture_output=True,
        )
        port = int(subprocess.check_output(["docker", "port", name, "6001/tcp"], text=True).strip().rsplit(":", 1)[1])
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=1):
                    pass
                ready = java(classpath, "CheckConnect", [str(port)], password, timeout=5)
                if ready.returncode == 0:
                    return client(classpath, port, "root", password)
            except OSError:
                pass
            time.sleep(0.5)
        raise RuntimeError("fresh reference container did not complete SQL handshake within 60 seconds")
    finally:
        subprocess.run(["docker", "stop", "-t", "5", name], stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL, timeout=15)


def assert_smoke(records):
    by_label = {record["label"]: record for record in records}
    if not by_label["jdbc-default-connect"].get("connected"):
        raise AssertionError("default Connector/J connection failed")
    for label in ["jdbc-use", "jdbc-insert-rollback", "jdbc-insert-commit"]:
        if "error" in by_label[label]:
            raise AssertionError(f"{label}: {by_label[label]['error']}")
    for label in ["jdbc-set-false", "jdbc-rollback", "jdbc-commit", "jdbc-set-true"]:
        if not by_label[label].get("ok"):
            raise AssertionError(f"{label}: {by_label[label].get('error')}")
    for label in ["outside-after-disconnect", "jdbc-outside-before-rollback", "jdbc-outside-after-rollback"]:
        ids = {row[0] for row in by_label[label]["rows"]}
        if ids & {"6", "11", "12"}:
            raise AssertionError(f"unexpected uncommitted row at {label}: {sorted(ids)}")
    committed = {row[0] for row in by_label["jdbc-outside-after-commit"]["rows"]}
    if "12" not in committed or "11" in committed:
        raise AssertionError(f"JDBC commit/rollback visibility: {sorted(committed)}")
    if by_label["variables-off"]["rows"] != [["0", "0", "1"]]:
        raise AssertionError("session and global autocommit values differ from expected")
    for label in ["drop-database", "drop-rollback", "drop-use-after-rollback", "drop-database-commit", "drop-commit-end"]:
        if "error" in by_label[label]:
            raise AssertionError(f"{label}: {by_label[label]['error']}")
    for label in ["drop-current", "drop-current-after-rollback"]:
        if by_label[label].get("rows") != [[""]]:
            raise AssertionError(f"{label}: current database should be empty")
    if by_label["drop-check-row"].get("rows") != [["42"]]:
        raise AssertionError("rolled back database did not retain its row")
    if by_label["drop-use-after-commit"].get("error", {}).get("code") != 1049:
        raise AssertionError("committed DROP DATABASE remained accessible")


def differences(reference, actual):
    if len(reference) != len(actual):
        raise ValueError("probe step counts differ")
    result = []
    for expected, observed in zip(reference, actual):
        if (expected["label"], expected.get("sql")) != (observed["label"], observed.get("sql")):
            raise ValueError("probe step order differs")
        # Extra flags beyond IN_TRANS/AUTOCOMMIT are not compared by this experiment.
        def normalized(row):
            return {key: (value & 3 if key == "status" else value) for key, value in row.items()
                    if key not in {"label", "sql", "session"}}
        if normalized(expected) != normalized(observed):
            result.append({"label": expected["label"], "reference": normalized(expected), "mors": normalized(observed)})
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "bin/mors")
    parser.add_argument("--tester", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--output", type=Path, required=True, help="new directory for synthetic evidence")
    parser.add_argument("--reference-image", help="optional local MO image; never pulled")
    parser.add_argument("--mo-source", type=Path, help="MO source tree, required with reference image")
    args = parser.parse_args()
    if bool(args.reference_image) != bool(args.mo_source):
        parser.error("--reference-image and --mo-source must be supplied together")
    binary = args.binary.resolve(strict=True)
    jars = [args.tester / "lib/mysql-connector-java-8.0.15.jar", args.tester / "lib/gson-2.8.5.jar"]
    if not all(path.is_file() for path in jars):
        raise ValueError("pinned tester jars missing; run make mo-tester first")
    args.output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="mors-jdbc-classes-") as classes:
        classpath = os.pathsep.join([classes, *(str(path.resolve()) for path in jars)])
        subprocess.run(["javac", "-d", classes, "-cp", classpath,
                        str(ROOT / "scripts/AutocommitProbe.java"), str(ROOT / "scripts/CheckConnect.java")], check=True)
        actual = run_mors(binary, classpath)
        (args.output / "mors.json").write_text(json.dumps(actual, indent=2, ensure_ascii=False) + "\n")
        assert_smoke(actual)
        summary = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(), "steps": len(actual),
                   "jdbc_smoke": "passed", "reference_image": args.reference_image}
        if args.reference_image:
            reference = run_reference(args.reference_image, args.mo_source.resolve(strict=True), classpath)
            (args.output / "reference.json").write_text(json.dumps(reference, indent=2, ensure_ascii=False) + "\n")
            assert_smoke(reference)
            mismatches = differences(reference, actual)
            (args.output / "differences.json").write_text(json.dumps(mismatches, indent=2, ensure_ascii=False) + "\n")
            summary["different_steps"] = len(mismatches)
        (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
        print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
