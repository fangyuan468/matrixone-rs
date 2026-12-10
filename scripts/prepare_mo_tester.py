#!/usr/bin/env python3
"""Fetch the pinned official tester and apply the documented local fixes."""
import argparse
import os
from pathlib import Path
import subprocess

from mo_regression import ROOT, TESTER_REVISION, checked


def prepare(destination):
    destination = destination.resolve()
    if not destination.exists():
        subprocess.run(["git", "clone", "https://github.com/matrixorigin/mo-tester.git",
                        str(destination)], check=True)
        subprocess.run(["git", "checkout", "--detach", TESTER_REVISION], cwd=destination, check=True)
    if checked(["git", "rev-parse", "HEAD"], destination) != TESTER_REVISION:
        raise ValueError("existing tester has a different revision; choose another destination")
    for name in ("mo-tester-metadata.patch", "mo-tester-builtin-cleanup.patch"):
        patch = ROOT / "upstream" / name
        reverse = subprocess.run(["git", "apply", "--reverse", "--check", str(patch)],
                                 cwd=destination, capture_output=True)
        if reverse.returncode != 0:
            subprocess.run(["git", "apply", "--check", str(patch)], cwd=destination, check=True)
            subprocess.run(["git", "apply", str(patch)], cwd=destination, check=True)
    subprocess.run(["mvn", "-q", "-DskipTests", "compile"], cwd=destination, check=True)
    jars = [p for p in sorted((destination / "lib").glob("*.jar"))
            if not p.name.startswith("mo-tester-")]
    classpath = os.pathsep.join(map(str, [destination / "target/classes", *jars]))
    for name in ("TesterMetadataCheck.java", "TesterCleanupCheck.java"):
        subprocess.run(["java", "-cp", classpath, str(ROOT / "scripts" / name)],
                       cwd=destination, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--destination", type=Path, default=ROOT / "target/mo-tester")
    prepare(parser.parse_args().destination)
