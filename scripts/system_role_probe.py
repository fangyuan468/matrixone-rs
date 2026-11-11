#!/usr/bin/env python3
"""Compare system-tenant roles and lifecycle on disposable MO and mors instances."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

import autocommit_probe as instances

ROOT = Path(__file__).resolve().parents[1]


def probe(classpath, port, user, password, class_name="SystemRoleProbe"):
    result = instances.java(classpath, class_name, [str(port), user], password)
    if result.returncode:
        raise RuntimeError("system-role JDBC probe failed: " + result.stderr[-3000:]
                           + "\ncompleted steps:\n" + result.stdout[-3000:])
    return dict(line.split("\t", 1) for line in result.stdout.splitlines())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--reference-image", required=True, help="existing local image; never pulled")
    parser.add_argument("--binary", type=Path, default=ROOT / "bin/mors")
    parser.add_argument("--tester", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--probe", choices=["system", "batch", "membership", "batch-user", "password", "bootstrap-password", "role-graph", "role-switch", "database-grant", "secondary-role", "display-grant", "table-grant", "revoke-if-exists", "account-management", "grant-option", "role-grant-option", "drop-grant-option", "privilege-cache", "alter-role", "manage-grants", "account-all", "database-all", "table-all", "truncate", "mixed-account-grant", "account-option", "denial", "user-boundary", "ownership-grant", "user-lock", "user-names", "default-db", "synccommit", "user-catalog"], default="system")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    jdbc = (args.tester / "lib/mysql-connector-java-8.0.15.jar").resolve(strict=True)
    source = args.mo_source.resolve(strict=True)
    args.output.mkdir(parents=True, exist_ok=False)
    class_name = {"system": "SystemRoleProbe", "batch": "BatchRoleProbe",
                  "membership": "MembershipProbe", "batch-user": "BatchUserProbe",
                  "password": "PasswordProbe", "bootstrap-password": "BootstrapPasswordProbe", "role-graph": "RoleGraphProbe",
                  "role-switch": "RoleSwitchProbe", "database-grant": "DatabaseGrantProbe",
                  "secondary-role": "SecondaryRoleProbe", "display-grant": "DisplayGrantProbe",
                  "table-grant": "TableGrantProbe", "revoke-if-exists": "RevokeIfExistsProbe",
                  "account-management": "AccountManagementProbe", "grant-option": "GrantOptionProbe",
                  "role-grant-option": "RoleGrantOptionProbe", "drop-grant-option": "DropGrantOptionProbe",
                  "privilege-cache": "PrivilegeCacheProbe", "alter-role": "AlterRoleProbe",
                  "manage-grants": "ManageGrantsProbe", "account-all": "AccountAllProbe",
                  "database-all": "DatabaseAllProbe", "table-all": "TableAllProbe",
                  "truncate": "TruncateProbe", "mixed-account-grant": "MixedAccountGrantProbe",
                  "account-option": "AccountOptionProbe", "denial": "DenialProbe",
                  "user-boundary": "UserBoundaryProbe", "ownership-grant": "OwnershipGrantProbe",
                  "user-lock": "UserLockProbe", "user-names": "UserNameProbe",
                  "default-db": "DefaultDatabaseProbe", "synccommit": "SyncCommitProbe",
                  "user-catalog": "CatalogProbe"}[args.probe]
    probe_source = ROOT / f"scripts/{class_name}.java"
    with tempfile.TemporaryDirectory(prefix="mors-system-role-classes-") as classes:
        classpath = os.pathsep.join([classes, str(jdbc)])
        subprocess.run(["javac", "-cp", classpath, "-d", classes,
                        str(ROOT / "scripts/OwnershipProbe.java"),
                        str(probe_source),
                        str(ROOT / "scripts/CheckConnect.java")], check=True)
        def run_probe(cp, port, user, password):
            return probe(cp, port, user, password, class_name)
        reference = instances.run_reference(args.reference_image, source, classpath, client=run_probe)
        actual = instances.run_mors(binary, classpath, client=run_probe)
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
        "probe_sha256": hashlib.sha256(probe_source.read_bytes()).hexdigest(),
        "reference": reference, "mors": actual, "differences": differences,
    }
    (args.output / "results.json").write_text(json.dumps(evidence, indent=2) + "\n")
    print(json.dumps(evidence, indent=2))


if __name__ == "__main__":
    main()
