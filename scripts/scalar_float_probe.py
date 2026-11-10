#!/usr/bin/env python3
"""Compare scalar FLOAT through JDBC on isolated servers and check upgrade gates."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import autocommit_probe as instances
from vector_slice_probe import running_mors

ROOT = Path(__file__).resolve().parents[1]


def probe(classpath, port, user, password, read_only=False):
    args = [str(port), user] + (["gate-read"] if read_only else [])
    result = instances.java(classpath, "ScalarFloatProbe", args, password)
    if result.returncode:
        raise RuntimeError("JDBC FLOAT probe failed: " + result.stderr[-3000:])
    return json.loads(result.stdout)


def assert_smoke(records):
    by_label = {record["label"]: record for record in records}
    values = {
        "float-double-column": [["-0.0"]], "float-int-precision": [],
        "float-prepared-precision": [["1.6777216E7"]],
        "float-plus-float": [["0.2"]], "float-plus-double": [["0.20000000149011612"]],
        "float-vector": [["[0.1, 0.2]"]], "after-overflow": [["1.0000001"]],
        "after-invalid": [["0.0"]], "after-prepared-string": [["1.25"]],
        "after-prepared-prefix": [["12.5"]], "after-prepared-overflow-string": [["3.4028235E38"]],
        "after-small": [["0.0"]],
    }
    for label, expected in values.items():
        if by_label[label].get("rows") != expected:
            raise AssertionError(f"{label}: {by_label[label]}")
    for label in ("select", "select-prepared", "select-empty"):
        field = by_label[label]["columns"][0]
        if (field["wire"], field["charset"], field["length"], field["flags"]) != (4, 63, 23, 0):
            raise AssertionError(f"{label} FLOAT metadata: {field}")
    if by_label["select"]["rows"][0][0] != "0.1" or by_label["select-prepared"]["rows"][0][0] != "0.10000000149011612":
        raise AssertionError("text and prepared FLOAT encoding differ from expected")
    if by_label["update-overflow"].get("error", {}).get("code") != 1690:
        raise AssertionError("numeric FLOAT overflow was not rejected")


def assert_reader_gate(binary, old, classpath):
    with tempfile.TemporaryDirectory(prefix="mors-float-reader-") as temporary:
        path = Path(temporary)
        with running_mors(binary, path) as port:
            assert_smoke(probe(classpath, port, "fixture", instances.PASSWORD))
        old_run = subprocess.run(
            [str(old), "serve", "--data", str(path / "data"), "--listen", "127.0.0.1:0", "--user", "fixture"],
            env=dict(os.environ, MORS_PASSWORD=instances.PASSWORD), text=True, capture_output=True, timeout=15,
        )
        if old_run.returncode == 0 or "unsupported storage format" not in old_run.stderr:
            raise AssertionError(f"old reader accepted v6: exit={old_run.returncode}, stderr={old_run.stderr}")
        with running_mors(binary, path) as port:
            records = probe(classpath, port, "fixture", instances.PASSWORD, read_only=True)
        if records[-1].get("rows") != [["1.6777216E7"]]:
            raise AssertionError(f"FLOAT data lost after old reader rejection: {records}")
    return "old v5 reader rejected v6; current reader reopened FLOAT data"


def assert_abi_gate(old_archive, old_go, old_header, new_archive, old_major=2, new_major=3):
    pairs = [(old_go, old_header, new_archive, new_major),
             (ROOT / "internal/kernel/native.go", ROOT / "api/native/mors.h", old_archive, old_major)]
    for go_source, header, archive, rejected_major in pairs:
        with tempfile.TemporaryDirectory(prefix="mors-float-abi-") as temporary:
            path = Path(temporary)
            for folder in ("api/native", "internal/kernel", "target/release", "cmd/probe"):
                (path / folder).mkdir(parents=True)
            shutil.copy2(go_source, path / "internal/kernel/native.go")
            shutil.copy2(header, path / "api/native/mors.h")
            shutil.copy2(archive, path / "target/release/libmors_bridge.a")
            (path / "go.mod").write_text("module probe\n\ngo 1.25.0\n")
            (path / "cmd/probe/main.go").write_text(
                'package main\nimport ("fmt"; "os"; "probe/internal/kernel")\n'
                'func main(){ _,err:=kernel.Info(); if err!=nil { fmt.Fprintln(os.Stderr,err); os.Exit(1) } }\n'
            )
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            env = dict(os.environ, CGO_ENABLED="1", CGO_CFLAGS=f"-DMORS_NATIVE_BUILD_ID={digest}")
            subprocess.run(["go", "build", "-o", "probe", "./cmd/probe"], cwd=path, env=env, check=True)
            result = subprocess.run([str(path / "probe")], cwd=path, text=True, capture_output=True, timeout=15)
            if result.returncode == 0 or f"unsupported kernel ABI major: {rejected_major}" not in result.stderr:
                raise AssertionError(f"cross-linked ABI accepted: {result.returncode}: {result.stderr}")
    return f"ABI {old_major} Go/{new_major} Rust and ABI {new_major} Go/{old_major} Rust both rejected"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "bin/mors")
    parser.add_argument("--baseline-binary", type=Path)
    parser.add_argument("--baseline-archive", type=Path)
    parser.add_argument("--baseline-go", type=Path)
    parser.add_argument("--baseline-header", type=Path)
    parser.add_argument("--tester", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--reference-image")
    parser.add_argument("--mo-source", type=Path)
    args = parser.parse_args()
    if bool(args.reference_image) != bool(args.mo_source):
        parser.error("--reference-image and --mo-source must be supplied together")
    old_parts = (args.baseline_archive, args.baseline_go, args.baseline_header)
    if any(old_parts) and not all(old_parts):
        parser.error("all baseline archive, Go source and header paths are required for the ABI gate")
    binary = args.binary.resolve(strict=True)
    jars = [args.tester / "lib/mysql-connector-java-8.0.15.jar", args.tester / "lib/gson-2.8.5.jar"]
    if not all(path.is_file() for path in jars):
        raise ValueError("pinned tester jars missing; run make mo-tester first")
    args.output.mkdir(parents=True, exist_ok=False)

    def save(name, value):
        (args.output / name).write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n")

    with tempfile.TemporaryDirectory(prefix="mors-float-classes-") as classes:
        classpath = os.pathsep.join([classes, *(str(path.resolve()) for path in jars)])
        subprocess.run(["javac", "-d", classes, "-cp", classpath, str(ROOT / "scripts/VectorMetricProbe.java"),
                        str(ROOT / "scripts/ScalarFloatProbe.java"), str(ROOT / "scripts/CheckConnect.java")], check=True)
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
        if all(old_parts):
            summary["abi_gate"] = assert_abi_gate(*(path.resolve(strict=True) for path in old_parts),
                                                   ROOT / "target/release/libmors_bridge.a")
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
