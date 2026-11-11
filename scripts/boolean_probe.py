#!/usr/bin/env python3
"""Compare BOOL paths using Connector/J and two disposable SQL services."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

from autocommit_probe import ROOT, java, run_mors, run_reference


def probe(classpath, port, user, password):
    results = {}
    for main in ("BoolProbe", "BoolCoercionProbe"):
        result = java(classpath, main, [str(port), user], password)
        if result.returncode:
            raise RuntimeError(f"{main} failed: {result.stderr[-3000:]}")
        blocks = re.split(r"(?m)^([a-z][a-z0-9.'-]*) \| ", result.stdout)
        if blocks[0].strip() or len(blocks) < 3 or len(blocks) % 2 != 1:
            raise ValueError(f"unexpected {main} output")
        for label, value in zip(blocks[1::2], blocks[2::2]):
            key = f"{main}/{label}"
            if key in results:
                raise ValueError(f"duplicate step {key}")
            results[key] = value.rstrip()
    return results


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
    with tempfile.TemporaryDirectory(prefix="mors-bool-jdbc-") as classes:
        classpath = os.pathsep.join([classes, str(jar)])
        subprocess.run(["javac", "-d", classes, "-cp", classpath,
                        *(str(ROOT / "scripts" / name) for name in
                          ("NarrowIntegerProbe.java", "BoolProbe.java", "BoolCoercionProbe.java", "CheckConnect.java"))],
                       check=True)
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
    print(json.dumps({"steps": evidence["steps"], "same_steps": evidence["same_steps"],
                      "different_steps": len(differences)}, indent=2))


if __name__ == "__main__":
    main()
