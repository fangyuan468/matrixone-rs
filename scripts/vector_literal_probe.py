#!/usr/bin/env python3
"""Compare vector literal parsing and errors using disposable SQL instances."""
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
    result = instances.java(classpath, "VectorLiteralProbe", [str(port), user], password)
    if result.returncode:
        raise RuntimeError("JDBC vector literal probe failed: " + result.stderr[-3000:])
    return json.loads(result.stdout)


def assert_smoke(records):
    by_label = {row["label"]: row for row in records}
    expected_rows = {
        "VECF32-sign-zero-dot": [["[1, 2, 3]"]],
        "VECF64-leading-dot": [["[0.5, 2, 3]"]],
        "VECF32-internal-spaces": [["[10, 2, 3]"]],
        "VECF64-underscores": [["[10, 2, 3]"]],
        "slice-short": [["[2, 3]"]],
        "after-errors": [["[1, 2, 3]", "[1, 2, 3]"]],
    }
    for label, expected in expected_rows.items():
        if by_label[label].get("rows") != expected:
            raise AssertionError(f"{label}: {by_label[label]}")
    errors = {
        "VECF32-empty": (20101, "internal error: malformed vector input: []"),
        "VECF64-bad-element": (20101, "internal error: error while casting bad to DOUBLE"),
        "insert-short": (20301, "invalid input: expected vector dimension 3 != actual dimension 2."),
        "distance-short": (20101, "internal error: vector dimension not matched"),
    }
    for label, (code, message) in errors.items():
        error = by_label[label].get("error", {})
        if (error.get("code"), error.get("state"), error.get("message")) != (code, "HY000", message):
            raise AssertionError(f"{label}: {by_label[label]}")
    if "error" not in by_label["prepared-update-short"]:
        raise AssertionError("invalid prepared update unexpectedly succeeded")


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

    with tempfile.TemporaryDirectory(prefix="mors-vector-literal-classes-") as classes:
        classpath = os.pathsep.join([classes, *(str(path.resolve()) for path in jars)])
        subprocess.run(["javac", "-d", classes, "-cp", classpath,
                        str(ROOT / "scripts/VectorMetricProbe.java"), str(ROOT / "scripts/VectorLiteralProbe.java"),
                        str(ROOT / "scripts/CheckConnect.java")], check=True)
        actual = instances.run_mors(binary, classpath, client=probe)
        assert_smoke(actual)
        save("mors.json", actual)
        summary = {"binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
                   "steps": len(actual), "smoke": "passed", "reference_image": args.reference_image}
        baseline = None
        if args.baseline_binary:
            old = args.baseline_binary.resolve(strict=True)
            baseline = instances.run_mors(old, classpath, client=probe)
            save("baseline.json", baseline)
            summary["baseline_sha256"] = hashlib.sha256(old.read_bytes()).hexdigest()
        if args.reference_image:
            reference = instances.run_reference(args.reference_image, args.mo_source.resolve(strict=True), classpath,
                                                client=probe)
            assert_smoke(reference)
            save("reference.json", reference)
            mismatches = instances.differences(reference, actual)
            save("differences.json", mismatches)
            summary["different_steps"] = len(mismatches)
            if baseline is not None:
                old_diff = instances.differences(reference, baseline)
                save("baseline-differences.json", old_diff)
                summary["baseline_different_steps"] = len(old_diff)
        save("summary.json", summary)
        print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
