#!/usr/bin/env python3
"""Compare signed/unsigned INT and MEDIUMINT with a disposable MO over JDBC."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from autocommit_probe import ROOT, java, run_mors, run_reference


def probe(classpath, port, user, password):
    result = java(classpath, "Integer32Probe", [str(port), user], password)
    if result.returncode:
        raise RuntimeError("JDBC probe failed: " + result.stderr[-3000:])
    for expected in ["{-2147483648,0,4294967295,-9223372036854775808}",
                     "[b,4,32,false]", "{a,INT(24)", "{b,INT UNSIGNED(24)"]:
        if expected not in result.stdout:
            raise AssertionError(f"missing integer probe result {expected!r}")
    if result.stdout.count("ERR 1690 22001") != 4:
        raise AssertionError("expected four signed/unsigned overflow errors")
    return result.stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "bin/mors")
    parser.add_argument("--tester", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--reference-image", required=True)
    parser.add_argument("--mo-source", type=Path, required=True)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    jar = (args.tester / "lib/mysql-connector-java-8.0.15.jar").resolve(strict=True)
    args.output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="mors-int32-jdbc-") as classes:
        classpath = os.pathsep.join([classes, str(jar)])
        subprocess.run(["javac", "-d", classes, "-cp", classpath,
                        str(ROOT / "scripts/NarrowIntegerProbe.java"),
                        str(ROOT / "scripts/Integer32Probe.java"),
                        str(ROOT / "scripts/CheckConnect.java")], check=True)
        actual = run_mors(binary, classpath, probe)
        reference = run_reference(args.reference_image, args.mo_source.resolve(strict=True), classpath, probe)
    (args.output / "mors.txt").write_text(actual)
    (args.output / "reference.txt").write_text(reference)
    summary = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
               "connector_sha256": hashlib.sha256(jar.read_bytes()).hexdigest(),
               "reference_image": args.reference_image, "steps": 26,
               "identical": actual == reference}
    (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))
    if not summary["identical"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
