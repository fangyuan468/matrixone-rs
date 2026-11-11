#!/usr/bin/env python3
"""Compare synthetic integer boundaries over text and server-prepared JDBC."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from autocommit_probe import ROOT, java, run_mors, run_reference


def probe(classpath, port, user, password):
    result = java(classpath, "NarrowIntegerProbe", [str(port), user], password)
    if result.returncode:
        raise RuntimeError("JDBC probe failed: " + result.stderr[-3000:])
    for required in ["{-128,255,-32768,65535}", "ERR 1690 22001"]:
        if required not in result.stdout:
            raise AssertionError(f"JDBC result did not include {required!r}")
    if result.stdout.count("ERR 1690 22001") != 6:
        raise AssertionError("expected six text/prepared overflow errors")
    return result.stdout


def split_schema_change(output):
    rows = output.splitlines(keepends=True)
    schema = [row for row in rows if row.startswith("schema_changed\t")]
    if len(schema) != 1:
        raise AssertionError("missing schema-change result")
    return "".join(row for row in rows if not row.startswith("schema_changed\t")), schema[0].strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "bin/mors")
    parser.add_argument("--tester", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--reference-image")
    parser.add_argument("--mo-source", type=Path)
    args = parser.parse_args()
    if bool(args.reference_image) != bool(args.mo_source):
        parser.error("--reference-image and --mo-source must be supplied together")
    binary = args.binary.resolve(strict=True)
    jar = (args.tester / "lib/mysql-connector-java-8.0.15.jar").resolve(strict=True)
    args.output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="mors-narrow-jdbc-") as classes:
        classpath = os.pathsep.join([classes, str(jar)])
        subprocess.run(["javac", "-d", classes, "-cp", classpath,
                        str(ROOT / "scripts/NarrowIntegerProbe.java"),
                        str(ROOT / "scripts/CheckConnect.java")], check=True)
        actual = run_mors(binary, classpath, probe)
        (args.output / "mors.txt").write_text(actual)
        actual_common, actual_schema = split_schema_change(actual)
        if actual_schema != "schema_changed\tERR 1615 HY000":
            raise AssertionError(f"unexpected schema-change result: {actual_schema}")
        result = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
                  "connector_sha256": hashlib.sha256(jar.read_bytes()).hexdigest(),
                  "steps": 20, "mors_assertions": "passed", "mors_schema_change": actual_schema}
        if args.reference_image:
            reference = run_reference(args.reference_image, args.mo_source.resolve(strict=True), classpath, probe)
            (args.output / "reference.txt").write_text(reference)
            reference_common, reference_schema = split_schema_change(reference)
            result.update(reference_image=args.reference_image, common_steps_identical=reference_common == actual_common,
                          reference_schema_change=reference_schema)
        (args.output / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
        print(json.dumps(result, indent=2))
        if args.reference_image and not result["common_steps_identical"]:
            raise SystemExit(1)


if __name__ == "__main__":
    main()
