#!/usr/bin/env python3
"""Compare exact DECIMAL using JDBC against isolated synthetic servers."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from autocommit_probe import ROOT, java, run_mors, run_reference


def probe(classpath, port, user, password):
    result = java(classpath, "DecimalProbe", [str(port), user], password)
    if result.returncode:
        raise RuntimeError("JDBC probe failed: " + result.stderr[-3000:])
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
    with tempfile.TemporaryDirectory(prefix="mors-decimal-jdbc-") as classes:
        classpath = os.pathsep.join([classes, str(jar)])
        subprocess.run(["javac", "-d", classes, "-cp", classpath,
                        str(ROOT / "scripts/NarrowIntegerProbe.java"),
                        str(ROOT / "scripts/DecimalProbe.java"),
                        str(ROOT / "scripts/CheckConnect.java")], check=True)
        actual = run_mors(binary, classpath, probe)
        reference = run_reference(args.reference_image, args.mo_source.resolve(strict=True), classpath, probe)
    (args.output / "mors.txt").write_text(actual)
    (args.output / "reference.txt").write_text(reference)
    summary = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
               "connector_sha256": hashlib.sha256(jar.read_bytes()).hexdigest(),
               "reference_image": args.reference_image, "identical": actual == reference}
    (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))
    if not summary["identical"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
