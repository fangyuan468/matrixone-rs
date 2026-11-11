#!/usr/bin/env python3
"""Compare TIMESTAMP behavior against a disposable MO container and mors."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from autocommit_probe import ROOT, java, run_mors, run_reference


def probe(classpath, port, user, password):
    result = java(classpath, "TimestampProbe", [str(port), user], password)
    if result.returncode:
        raise RuntimeError("JDBC probe failed: " + result.stderr[-3000:])
    steps = {}
    for line in result.stdout.splitlines():
        label, value = line.split("\t", 1)
        if label in steps:
            raise ValueError(f"duplicate probe label {label}")
        steps[label] = value
    return steps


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
    with tempfile.TemporaryDirectory(prefix="mors-timestamp-jdbc-") as classes:
        classpath = os.pathsep.join([classes, str(jar)])
        subprocess.run(["javac", "-d", classes, "-cp", classpath,
                        str(ROOT / "scripts/OwnershipProbe.java"),
                        str(ROOT / "scripts/DefaultProbe.java"),
                        str(ROOT / "scripts/TimestampProbe.java"),
                        str(ROOT / "scripts/CheckConnect.java")], check=True)
        actual = run_mors(binary, classpath, probe)
        reference = run_reference(args.reference_image, args.mo_source.resolve(strict=True), classpath, probe)
    if actual.keys() != reference.keys():
        raise ValueError("probe steps differ")
    differences = {key: {"reference": reference[key], "actual": actual[key]}
                   for key in actual if actual[key] != reference[key]}
    evidence = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
                "connector_sha256": hashlib.sha256(jar.read_bytes()).hexdigest(),
                "reference_image": args.reference_image, "steps": len(actual),
                "same_steps": len(actual) - len(differences), "differences": differences,
                "actual": actual, "reference": reference}
    (args.output / "results.json").write_text(json.dumps(evidence, indent=2, ensure_ascii=False) + "\n")
    print(json.dumps({key: evidence[key] for key in ("steps", "same_steps", "differences")}, indent=2))


if __name__ == "__main__":
    main()
