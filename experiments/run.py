#!/usr/bin/env python3
"""Disposable synthetic experiments. Never connects to an existing database."""
import argparse
import collections
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import selectors
import shutil
import signal
import statistics
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]


def command(args, cwd=ROOT, timeout=180, check=True, env=None):
    p = subprocess.run([str(x) for x in args], cwd=cwd, capture_output=True,
                       text=True, timeout=timeout, env=env)
    if check and p.returncode:
        raise RuntimeError(f"{args!r} failed ({p.returncode})\n{p.stdout}\n{p.stderr}")
    return p


def json_stream(text):
    decoder = json.JSONDecoder()
    offset = 0
    while offset < len(text):
        if text[offset].isspace():
            offset += 1
            continue
        obj, offset = decoder.raw_decode(text, offset)
        yield obj


def audit_mo(source):
    if source is None:
        return {"status": "Unverified", "reason": "pass --mo-source to audit MO"}
    source = source.resolve()
    result = command(["go", "list", "-deps", "-e", "-json", "./pkg/frontend"], source)
    packages = {p["ImportPath"]: p for p in json_stream(result.stdout)}
    prefix = "github.com/matrixorigin/matrixone/"
    start = prefix + "pkg/frontend"
    queue = collections.deque([[start]])
    paths = {}
    while queue:
        path = queue.popleft()
        if path[-1] in paths:
            continue
        paths[path[-1]] = path
        for child in packages.get(path[-1], {}).get("Imports", []):
            queue.append(path + [child])
    targets = ["pkg/sql/parsers", "pkg/sql/compile", "pkg/txn/client",
               "pkg/vm/engine/disttae", "pkg/container/vector"]
    errors = [{"package": key, "error": value["Error"]}
              for key, value in packages.items() if "Error" in value]
    own = [p for p in packages if p.startswith(prefix)]
    return {"status": "Confirmed dependency graph" if not errors else "Unverified (go list errors)",
            "revision": command(["git", "rev-parse", "HEAD"], source).stdout.strip(),
            "packages": len(packages), "mo_packages": len(own), "errors": errors,
            "paths": {t: paths.get(prefix + t) for t in targets},
            "scope": "go list on darwin/arm64 default tags; dependency graph, not MO build or runtime profile"}


def ready_child(args, stage):
    p = subprocess.Popen([str(x) for x in args], cwd=ROOT, stdout=subprocess.PIPE,
                         stderr=subprocess.PIPE, text=True)
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(p.stdout, selectors.EVENT_READ)
            if not selector.select(timeout=15):
                raise RuntimeError(f"child did not reach {stage}")
        line = p.stdout.readline().strip()
        if line != f"READY {stage}":
            raise RuntimeError(f"unexpected child checkpoint: {line!r}")
        return p
    except BaseException:
        p.kill()
        out, err = p.communicate(timeout=10)
        print(f"child failed: {out} {err}", flush=True)
        raise


def kill_child(p):
    p.kill()  # SIGKILL: no destructors, rollback or orderly checkpoint.
    out, err = p.communicate(timeout=15)
    if p.returncode != -signal.SIGKILL:
        raise RuntimeError(f"expected SIGKILL, got {p.returncode}: {out} {err}")


def cpu_seconds(text):
    parts = text.strip().split(":")
    return sum(float(x) * (60 ** i) for i, x in enumerate(reversed(parts)))


def idle_sample(p):
    def sample():
        rss, cpu = command(["ps", "-p", str(p.pid), "-o", "rss=,time="]).stdout.split()
        return int(rss) * 1024, cpu_seconds(cpu)
    rss0, cpu0 = sample()
    start = time.monotonic()
    time.sleep(1)
    rss1, cpu1 = sample()
    elapsed = time.monotonic() - start
    return {"rss_bytes": max(rss0, rss1), "sample_seconds": elapsed,
            "cpu_time_delta_seconds": cpu1 - cpu0,
            "cpu_percent_one_core": 100 * (cpu1 - cpu0) / elapsed,
            "scope": "quiescent component harness after 10000-row scan; ps CPU time resolution applies"}


def storage_experiments(directory):
    binary = ROOT / "target/release/storage-lab"
    reports = []
    for backend in ["rocksdb", "sqlite"]:
        print(f"Running {backend} transactions / process-crash recovery", flush=True)
        benches = []
        for run in range(3):
            path = directory / backend / f"bench-{run}"
            benches.append(json.loads(command([binary, backend, "bench", path]).stdout))
        crashes = []
        for stage in ["half-write", "pre-commit", "post-commit"]:
            for run in range(5):
                path = directory / backend / f"crash-{stage}-{run}"
                command([binary, backend, "seed", path])
                p = ready_child([binary, backend, "crash", path, stage], stage)
                kill_child(p)
                committed = int(stage == "post-commit")
                start = time.monotonic_ns()
                command([binary, backend, "check", path, committed])
                crashes.append({"stage": stage, "iteration": run, "expected_transfers": committed,
                                "all_10000_accounts": "passed", "signal": "SIGKILL",
                                "reopen_and_full_check_us": (time.monotonic_ns() - start) / 1000})
        path = directory / backend / "idle"
        command([binary, backend, "seed", path])
        p = ready_child([binary, backend, "idle", path], "idle")
        try:
            idle = idle_sample(p)
        finally:
            kill_child(p)
        # Destructive injection only on a cleanly closed disposable COPY.
        original = directory / backend / "format-original"
        command([binary, backend, "seed", original])
        corrupt = directory / backend / "format-corrupt"
        shutil.copytree(original, corrupt)
        filename = "data.rocks/CURRENT" if backend == "rocksdb" else "data.sqlite"
        with (corrupt / filename).open("r+b") as file:
            file.write(b"\xa5" * 32)
        rejected = command([binary, backend, "check", corrupt, "0"], check=False)
        if rejected.returncode == 0:
            raise RuntimeError(f"{backend} silently accepted destroyed file header")
        reports.append({"backend": backend, "benchmarks": benches, "crashes": crashes,
                        "idle": idle, "destroyed_header": {"rejected": True,
                        "exit_code": rejected.returncode, "error": rejected.stderr.strip()},
                        "limitations": "process kill only, not power loss or mid-fsync fault; no disk-full or network tests"})
    return reports


def ffi_experiments():
    print("Running Go → C → Rust correctness, concurrency and batch benchmarks", flush=True)
    with (ROOT / "target/release/libmors_bridge.a").open("rb") as archive:
        native_id = hashlib.file_digest(archive, "sha256")
    for header in ["mors.h", "experiments.h"]:
        native_id.update((ROOT / "api/native" / header).read_bytes())
    env = dict(os.environ)
    env["CGO_CFLAGS"] = env.get("CGO_CFLAGS", "-O2 -g") + " -DMORS_NATIVE_BUILD_ID=" + native_id.hexdigest()
    tests = command(["go", "test", "-race", "-tags", "experiments", "-count=1", "-v", "./internal/kernel"], env=env)
    cancellations = [int(x) for x in re.findall(r"cancel_return_us=(\d+)", tests.stdout)]
    assert len(cancellations) == 32
    benchmark = command(["go", "test", "-tags", "experiments", "-run", "^$",
                         "-bench", "BenchmarkLabSum", "-benchtime=200ms", "-count=3", "./internal/kernel"], env=env)
    return {"race_tests": tests.stdout, "benchmark_raw": benchmark.stdout,
            "cancellation_us": cancellations,
            "cancel_median_us": statistics.median(cancellations),
            "cancel_max_us": max(cancellations),
            "scope": "synthetic sum and cooperative loop, not SQL execution, Arrow, streaming or a process-wide memory budget"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path)
    parser.add_argument("--output", type=Path, default=ROOT / "target/experiments/results.json")
    args = parser.parse_args()
    output = args.output.resolve()
    output.parent.mkdir(parents=True, exist_ok=True)
    report = {"status": "running", "started_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
              "host": platform.platform(), "machine": platform.machine(),
              "go": command(["go", "version"]).stdout.strip(),
              "rust": command(["rustc", "--version"]).stdout.strip(),
              "revision": command(["git", "rev-parse", "HEAD"]).stdout.strip(),
              "working_tree_dirty": bool(command(["git", "status", "--porcelain"]).stdout),
              "source_sha256": {str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest()
                  for p in [ROOT / "Cargo.lock", ROOT / "Cargo.toml", ROOT / "Makefile",
                            ROOT / "rust-toolchain.toml", ROOT / "go.mod", Path(__file__).resolve(),
                            *sorted((ROOT / "api/native").glob("*.h")),
                            *sorted((ROOT / "crates").glob("*/Cargo.toml")),
                            *sorted((ROOT / "crates").rglob("*.rs")),
                            *sorted((ROOT / "internal/kernel").glob("*.go"))]}}
    if platform.system() == "Darwin":
        report["cpu"] = command(["sysctl", "-n", "machdep.cpu.brand_string"]).stdout.strip()
        report["ram_bytes"] = int(command(["sysctl", "-n", "hw.memsize"]).stdout)
    try:
        print("Auditing actual MO frontend imports", flush=True)
        report["mo_frontend"] = audit_mo(args.mo_source)
        print("Building locked, feature-gated experiment binaries", flush=True)
        command(["cargo", "build", "--release", "--locked", "--workspace", "--features", "experiments"])
        report["ffi"] = ffi_experiments()
        with tempfile.TemporaryDirectory(prefix="mors-experiments-") as name:
            directory = Path(name)
            report["storage"] = storage_experiments(directory)
            print("Opening a synthetic account directory", flush=True)
            account_dir = directory / "accounts"
            account_lab = ROOT / "target/release/account-open-lab"
            seed = command([account_lab, "seed", account_dir, "1000"])
            opened = command([account_lab, "open", account_dir])
            report["account_open"] = {"seed": seed.stdout.strip(), "open": opened.stdout.strip(),
                                      "scope": "synthetic startup smoke; not a resource benchmark"}
            print("Running vector ground truth, tenant-filter, reload and delete experiments", flush=True)
            report["vectors"] = [json.loads(command([ROOT / "target/release/vector-lab",
                                                    directory / f"vectors-{i}"]).stdout)
                                 for i in range(3)]
        report["status"] = "passed"
    except BaseException as error:
        report["status"] = "failed"
        report["error"] = str(error)
        raise
    finally:
        output.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
        print(f"Result: {report['status']} — {output}", flush=True)


if __name__ == "__main__":
    main()
