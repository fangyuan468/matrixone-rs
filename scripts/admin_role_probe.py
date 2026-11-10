#!/usr/bin/env python3
"""Compare administrator role login using two disposable local SQL instances."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

import autocommit_probe as instances

ROOT = Path(__file__).resolve().parents[1]


def probe(classpath, port, user, password):
    result = instances.java(classpath, "AdminRoleProbe", [str(port), user], password)
    if result.returncode:
        raise RuntimeError("JDBC administrator probe failed: " + result.stderr[-3000:])
    rows = {}
    for line in result.stdout.splitlines():
        label, *values = line.split()
        rows[label] = {name: value == "true" for name, value in
                       (item.split("=", 1) for item in values)}
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--reference-image", required=True, help="existing local MO image; never pulled")
    parser.add_argument("--binary", type=Path, default=ROOT / "bin/mors")
    parser.add_argument("--tester", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    jdbc = (args.tester / "lib/mysql-connector-java-8.0.15.jar").resolve(strict=True)
    source = args.mo_source.resolve(strict=True)
    args.output.mkdir(parents=True, exist_ok=False)

    with tempfile.TemporaryDirectory(prefix="mors-admin-role-classes-") as classes:
        classpath = os.pathsep.join([classes, str(jdbc)])
        subprocess.run(["javac", "-cp", classpath, "-d", classes,
                        str(ROOT / "scripts/AdminRoleProbe.java"),
                        str(ROOT / "scripts/CheckConnect.java")], check=True)
        reference = instances.run_reference(args.reference_image, source, classpath, client=probe)
        actual = instances.run_mors(binary, classpath, client=probe)

    # Do not count rejected public-role login as compatible: it is an explicit
    # restriction until a lower-privilege session is implemented.
    if reference.keys() != actual.keys():
        raise ValueError("reference and mors probe steps differ")
    for label in ("default", "explicit", "hash"):
        if actual[label] != {"login": True, "select": True, "create_database": True}:
            raise ValueError(f"expected initial administrator access for {label}")
    for label in ("public", "unknown_role", "unknown_user", "bad_password"):
        if actual[label]["login"]:
            raise ValueError(f"unexpected mors access for {label}")
    image_id = subprocess.check_output(
        ["docker", "image", "inspect", args.reference_image, "--format", "{{.Id}}"], text=True).strip()
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip()
    evidence = {
        "note": "Image/source version equivalence is unverified; public role is intentionally unsupported.",
        "reference_image": args.reference_image, "reference_image_id": image_id,
        "source_revision": revision, "mors_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "jdbc_sha256": hashlib.sha256(jdbc.read_bytes()).hexdigest(),
        "probe_sha256": hashlib.sha256((ROOT / "scripts/AdminRoleProbe.java").read_bytes()).hexdigest(),
        "reference": reference, "mors": actual,
        "differences": {label: {"reference": reference[label], "mors": actual[label]}
                        for label in reference if reference[label] != actual[label]},
    }
    (args.output / "results.json").write_text(json.dumps(evidence, indent=2) + "\n")
    print(json.dumps(evidence, indent=2))


if __name__ == "__main__":
    main()
