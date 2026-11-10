#!/usr/bin/env python3
"""Compare vector slicing with a fresh, isolated MO and Connector/J."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import time

import autocommit_probe as instances

ROOT = Path(__file__).resolve().parents[1]


def probe(classpath, port, user, password, read_only=False):
    args = [str(port), user] + (["gate-read"] if read_only else [])
    result = instances.java(classpath, "VectorSliceProbe", args, password)
    if result.returncode:
        raise RuntimeError("JDBC vector slice probe failed: " + result.stderr[-3000:])
    return json.loads(result.stdout)


def assert_smoke(records):
    by_label = {record["label"]: record for record in records}
    expected_rows = {
        "f-start-0": [["[]"]], "f-start--2": [["[2.4, 3]"]],
        "d-start-2": [["[2.4, 3]"]], "prepared-empty": [["[]"]],
        "null-vector": [[None]], "null-start": [[None]], "null-length": [[None]],
        "nested-empty": [["[]"]], "sum-empty": [["0.0"]],
        "distance-empty": [["0.0"]], "cosine-empty": [["0.0"]],
        "add-empty": [["[]"]], "write-select": [["[2, 3]"]],
        "write-empty-select": [["[]"]],
    }
    for label, expected in expected_rows.items():
        if by_label[label].get("rows") != expected:
            raise AssertionError(f"{label}: {by_label[label]}")
    column = by_label["prepared-empty"]["columns"][0]
    if (column["wire"], column["charset"], column["length"]) != (15, 33, 196605):
        raise AssertionError(f"prepared vector metadata: {column}")
    for label in ["empty-text", "write-raw-short", "write-raw-empty"]:
        if "error" not in by_label[label]:
            raise AssertionError(f"{label} unexpectedly accepted")
    for label in ["write-cast-short", "write-slice-short", "write-slice-empty",
                  "write-wide-short", "write-narrow-to-wide"]:
        if by_label[label].get("affected") != 1:
            raise AssertionError(f"{label}: {by_label[label]}")


@contextmanager
def running_mors(binary, path):
    log_path = path / "server.log"
    with log_path.open("w") as log:
        server = subprocess.Popen(
            [str(binary), "serve", "--data", str(path / "data"), "--listen", "127.0.0.1:0", "--user", "fixture"],
            env=dict(os.environ, MORS_PASSWORD=instances.PASSWORD), stdout=subprocess.DEVNULL, stderr=log,
            start_new_session=True,
        )
        try:
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                port = re.search(r"127\.0\.0\.1:(\d+)", log_path.read_text())
                if port:
                    yield port.group(1)
                    return
                if server.poll() is not None:
                    raise RuntimeError("disposable reader-gate server exited before accepting connections")
                time.sleep(0.02)
            raise RuntimeError("disposable reader-gate server did not start")
        finally:
            if server.poll() is None:
                os.killpg(server.pid, signal.SIGTERM)
                try:
                    server.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    os.killpg(server.pid, signal.SIGKILL)
                    server.wait()


def assert_reader_gate(binary, old, classpath):
    with tempfile.TemporaryDirectory(prefix="mors-vector-reader-gate-") as temporary:
        path = Path(temporary)
        with running_mors(binary, path) as port:
            assert_smoke(probe(classpath, port, "fixture", instances.PASSWORD))
        old_run = subprocess.run(
            [str(old), "serve", "--data", str(path / "data"), "--listen", "127.0.0.1:0", "--user", "fixture"],
            env=dict(os.environ, MORS_PASSWORD=instances.PASSWORD), text=True, capture_output=True, timeout=15,
        )
        if old_run.returncode == 0 or "unsupported storage format" not in old_run.stderr:
            raise AssertionError(f"old reader did not reject v5: exit={old_run.returncode}, stderr={old_run.stderr}")
        with running_mors(binary, path) as port:
            records = probe(classpath, port, "fixture", instances.PASSWORD, read_only=True)
        rows = {record["label"]: record.get("rows") for record in records}
        if rows.get("gate-short") != [["[2, 3]"]] or rows.get("gate-empty") != [["[]"]]:
            raise AssertionError(f"v5 data lost after rejection: {rows}")
    return {"old_reader": "rejected unsupported storage format", "new_reader": "reopened short and empty vectors"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "bin/mors")
    parser.add_argument("--baseline-binary", type=Path)
    parser.add_argument("--tester", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--reference-image")
    parser.add_argument("--mo-source", type=Path)
    args = parser.parse_args()
    if bool(args.reference_image) != bool(args.mo_source):
        parser.error("--reference-image and --mo-source must be supplied together")
    binary = args.binary.resolve(strict=True)
    jars = [args.tester / "lib/mysql-connector-java-8.0.15.jar", args.tester / "lib/gson-2.8.5.jar"]
    if not all(path.is_file() for path in jars):
        raise ValueError("pinned tester jars missing; run make mo-tester first")
    args.output.mkdir(parents=True, exist_ok=False)

    def save(name, value):
        (args.output / name).write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n")

    with tempfile.TemporaryDirectory(prefix="mors-vector-slice-classes-") as classes:
        classpath = os.pathsep.join([classes, *(str(path.resolve()) for path in jars)])
        subprocess.run(["javac", "-d", classes, "-cp", classpath,
                        str(ROOT / "scripts/VectorMetricProbe.java"), str(ROOT / "scripts/VectorSliceProbe.java"),
                        str(ROOT / "scripts/CheckConnect.java")], check=True)
        actual = instances.run_mors(binary, classpath, client=probe)
        assert_smoke(actual)
        save("mors.json", actual)
        summary = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(), "steps": len(actual),
                   "smoke": "passed", "reference_image": args.reference_image}
        baseline = None
        if args.baseline_binary:
            old = args.baseline_binary.resolve(strict=True)
            baseline = instances.run_mors(old, classpath, client=probe)
            save("baseline.json", baseline)
            summary["baseline_sha256"] = hashlib.sha256(old.read_bytes()).hexdigest()
            summary["reader_gate"] = assert_reader_gate(binary, old, classpath)
        if args.reference_image:
            reference = instances.run_reference(args.reference_image, args.mo_source.resolve(strict=True), classpath,
                                                client=probe)
            assert_smoke(reference)
            save("reference.json", reference)
            differences = instances.differences(reference, actual)
            save("differences.json", differences)
            summary["different_steps"] = len(differences)
            if baseline is not None:
                old_diff = instances.differences(reference, baseline)
                save("baseline-differences.json", old_diff)
                summary["baseline_different_steps"] = len(old_diff)
        save("summary.json", summary)
        print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
