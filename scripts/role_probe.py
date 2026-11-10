#!/usr/bin/env python3
"""Compare role/privilege behavior on disposable MO and mors instances."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

import autocommit_probe as instances

ROOT = Path(__file__).resolve().parents[1]


def probe(classpath, port, user, password):
    result = instances.java(classpath, "RoleProbe", [str(port), user], password)
    if result.returncode:
        raise RuntimeError("role probe failed: " + result.stderr[-3000:])
    return dict(line.split("\t", 1) for line in result.stdout.splitlines())


def sqlite_cached_authorizer():
    # Python sqlite3 caches prepared statements. A permission change without
    # invalidating the statement must not be assumed to rerun the callback.
    db = sqlite3.connect(":memory:")
    db.execute("CREATE TABLE protected(v INTEGER)")
    db.execute("INSERT INTO protected VALUES(42)")
    state = {"allow": True, "calls": 0}

    def authorize(action, table, _column, _database, _source):
        if action == sqlite3.SQLITE_READ and table == "protected":
            state["calls"] += 1
            return sqlite3.SQLITE_OK if state["allow"] else sqlite3.SQLITE_DENY
        return sqlite3.SQLITE_OK

    db.set_authorizer(authorize)
    first = db.execute("SELECT v FROM protected").fetchone()[0]
    calls_before = state["calls"]
    state["allow"] = False
    try:
        second = db.execute("SELECT v FROM protected").fetchone()[0]
    except sqlite3.DatabaseError:
        second = "DENIED"
    calls_after = state["calls"]
    db.close()
    return {"sqlite_version": sqlite3.sqlite_version, "first": first,
            "after_policy_change": second, "calls_before": calls_before,
            "calls_after": calls_after}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--reference-image", required=True, help="existing local image; never pulled")
    parser.add_argument("--binary", type=Path, default=ROOT / "bin/mors")
    parser.add_argument("--tester", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    jdbc = (args.tester / "lib/mysql-connector-java-8.0.15.jar").resolve(strict=True)
    source = args.mo_source.resolve(strict=True)
    args.output.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="mors-role-classes-") as classes:
        classpath = os.pathsep.join([classes, str(jdbc)])
        subprocess.run(["javac", "-cp", classpath, "-d", classes,
                        str(ROOT / "scripts/RoleProbe.java"),
                        str(ROOT / "scripts/CheckConnect.java")], check=True)
        reference = instances.run_reference(args.reference_image, source, classpath, client=probe)
        actual = instances.run_mors(binary, classpath, client=probe)
    keys = sorted(reference.keys() | actual.keys())
    differences = {key: {"reference": reference.get(key, "NOT_EXECUTED"),
                         "mors": actual.get(key, "NOT_EXECUTED")}
                   for key in keys if reference.get(key) != actual.get(key)}
    evidence = {
        "note": "Image/source version equivalence is unverified; NOT_EXECUTED is distinct from failure.",
        "reference_image": args.reference_image,
        "reference_image_id": subprocess.check_output(
            ["docker", "image", "inspect", args.reference_image, "--format", "{{.Id}}"], text=True).strip(),
        "source_revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=source, text=True).strip(),
        "mors_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "jdbc_sha256": hashlib.sha256(jdbc.read_bytes()).hexdigest(),
        "probe_sha256": hashlib.sha256((ROOT / "scripts/RoleProbe.java").read_bytes()).hexdigest(),
        "reference": reference, "mors": actual, "differences": differences,
        "sqlite_cached_authorizer": sqlite_cached_authorizer(),
    }
    (args.output / "results.json").write_text(json.dumps(evidence, indent=2) + "\n")
    print(json.dumps(evidence, indent=2))


if __name__ == "__main__":
    main()
