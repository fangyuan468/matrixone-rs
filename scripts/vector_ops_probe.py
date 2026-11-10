#!/usr/bin/env python3
"""Compare vector operators with a fresh, isolated MO and Connector/J."""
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
    result = instances.java(classpath, "VectorOpsProbe", [str(port), user], password)
    if result.returncode:
        raise RuntimeError("JDBC vector operator probe failed: " + result.stderr[-3000:])
    return json.loads(result.stdout)


def validate_mors(records):
    by_label = {record["label"]: record for record in records}
    expected_rows = {
        "add-f32": [["[2, 4, 6]"]], "add-prepared": [["[2, 4, 6]"]],
        "sub-integer-left": None, "div-integer-left": None,
        "round-div-scalar": [["[5592405.5, 0.033333335, -0.6666667]"]],
        "nulls": [[None]], "no-rows": [], "compare-mixed": [["0"]],
        "compare-dim": [["1"]], "compare-null": [[None]],
        "order": [["[0, 0, 0]"], ["[1, 2, 3]"]],
    }
    for label, expected in expected_rows.items():
        if expected is None:
            if by_label[label].get("error", {}).get("code") != 20203:
                raise AssertionError(f"{label}: expected invalid operand error")
        elif by_label[label].get("rows") != expected:
            raise AssertionError(f"{label}: unexpected result {by_label[label]}")
    if by_label["div-zero-vector"].get("error", {}).get("code") != 1365:
        raise AssertionError("division by zero was not rejected")
    for label in ("add-f32", "add-prepared", "nulls", "no-rows", "order"):
        column = by_label[label]["columns"][0]
        if (column["wire"], column["charset"], column["length"], column["flags"]) != (15, 33, 9, 0):
            raise AssertionError(f"{label}: unexpected vector field {column}")
    column = by_label["compare-null"]["columns"][0]
    if (column["wire"], column["charset"], column["length"], column["flags"]) != (1, 63, 1, 0):
        raise AssertionError(f"unexpected boolean field {column}")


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

    with tempfile.TemporaryDirectory(prefix="mors-vector-ops-classes-") as classes:
        classpath = os.pathsep.join([classes, *(str(path.resolve()) for path in jars)])
        subprocess.run(["javac", "-d", classes, "-cp", classpath,
                        str(ROOT / "scripts/VectorMetricProbe.java"), str(ROOT / "scripts/VectorOpsProbe.java"),
                        str(ROOT / "scripts/CheckConnect.java")], check=True)
        actual = instances.run_mors(binary, classpath, client=probe)
        save("mors.json", actual)
        validate_mors(actual)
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
