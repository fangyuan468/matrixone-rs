#!/usr/bin/env python3
"""Run the stage-103 MO/mo-rust comparison in disposable non-6001 containers."""
import argparse
import collections
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import socket
import subprocess
import sys
import time
import tomllib

ROOT = Path(__file__).resolve().parents[1]
MO_SOURCE_EXPECTED = tomllib.loads((ROOT / "upstream/matrixone.toml").read_text())["commit"]
OFFICIAL_FILES = [
    "benchmark/tpch/01_DDL/01_create_table.sql",
    "benchmark/tpch/02_LOAD/10_select_count.sql",
    "benchmark/tpch/03_QUERIES/q1.sql",
    "benchmark/tpch/03_QUERIES/q6.sql",
]
PROTECTED_CONTAINERS = ["matrixflow-mo", "kb-single-file-regression-mo", "mf-pr22011-cj-mo", "fy_docker_mo"]


def checked(arguments, timeout=60):
    return subprocess.check_output(arguments, text=True, timeout=timeout).strip()


def free_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    if port == 6001:
        return free_port()
    return port


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")


def local_port_open(port):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.5):
            return True
    except OSError:
        return False


def start_loopback_forwards(ports, output):
    records = {kind: {"mode": "direct", "port": port} for kind, port in ports.items()}
    missing = [kind for kind, port in ports.items() if not local_port_open(port)]
    if not missing:
        write_json(output / "port-forwards.json", records)
        return []
    if checked(["docker", "context", "show"]) != "colima":
        raise RuntimeError(f"published loopback ports are unreachable: {missing}")
    config = output / "colima-ssh-config"
    config.write_text(checked(["colima", "ssh-config"]) + "\n")
    config.chmod(0o600)
    host = next((line.split()[1] for line in config.read_text().splitlines()
                 if line.startswith("Host ") and len(line.split()) == 2), None)
    if not host or not re.fullmatch(r"[a-zA-Z0-9_.-]+", host):
        raise ValueError("cannot determine the Colima SSH host")
    active = []
    try:
        for kind in missing:
            port = ports[kind]
            log = (output / f"{kind}-port-forward.log").open("w")
            process = subprocess.Popen([
                "ssh", "-F", str(config), "-N", "-T", "-o", "BatchMode=yes",
                "-o", "ExitOnForwardFailure=yes", "-o", "ControlMaster=no", "-o", "ControlPath=none",
                "-L", f"127.0.0.1:{port}:127.0.0.1:{port}", host,
            ], stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
            active.append((process, log))
            deadline = time.monotonic() + 10
            while not local_port_open(port):
                if process.poll() is not None:
                    raise RuntimeError(f"{kind} Colima port forward exited with {process.returncode}")
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"{kind} Colima port forward did not open {port}")
                time.sleep(0.1)
            records[kind] = {"mode": "colima-ssh", "port": port, "pid": process.pid}
        write_json(output / "port-forwards.json", records)
        config.unlink()
        return active
    except Exception:
        stop_loopback_forwards(active)
        config.unlink(missing_ok=True)
        raise


def stop_loopback_forwards(active):
    for process, _ in active:
        if process.poll() is None:
            process.terminate()
    for process, log in active:
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
        log.close()


def container_state(name):
    result = subprocess.run(["docker", "container", "inspect", name], capture_output=True, text=True)
    if result.returncode:
        return {"name": name, "exists": False}
    value = json.loads(result.stdout)[0]
    return {"name": name, "exists": True, "id": value["Id"], "status": value["State"]["Status"],
            "started_at": value["State"].get("StartedAt"), "image": value["Image"]}


def ensure_absent(names):
    for kind, name in names:
        command = ["docker", "container" if kind == "container" else "volume", "inspect", name]
        result = subprocess.run(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if result.returncode == 0:
            raise RuntimeError(f"refusing to replace existing {kind} {name}")


def image_metadata(image):
    value = json.loads(checked(["docker", "image", "inspect", image]))[0]
    return {"reference": image, "id": value["Id"], "repo_digests": value.get("RepoDigests", []),
            "created": value.get("Created"), "labels": value.get("Config", {}).get("Labels") or {}}


def binary_sha256(image, binary, checksum_file=False):
    if checksum_file:
        output = checked(["docker", "run", "--rm", "--entrypoint", "/bin/cat", image,
                          "/usr/local/share/mors/mors.sha256"])
    else:
        output = checked(["docker", "run", "--rm", "--entrypoint", "/usr/bin/sha256sum", image, binary], timeout=120)
    digest = output.split()[0]
    if not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise ValueError(f"cannot determine binary hash for {image}")
    return digest


def run_logged(arguments, log_path, env=None, timeout=None):
    with log_path.open("w") as log:
        result = subprocess.run(arguments, stdout=log, stderr=subprocess.STDOUT, env=env, timeout=timeout)
    return result.returncode


def summarize_report(report):
    """Derive ratios only when both targets have complete, correct measurements."""
    statuses = collections.Counter(item["status"] for item in report["comparisons"])
    comparisons = []
    known_approximations = []
    for item in report["comparisons"]:
        if item["status"] == "match":
            continue
        entry = {key: item[key] for key in ["phase", "scope", "statement_index", "status",
                 "rows_match", "column_names_match", "column_types_match", "affected_rows_match"]}
        if item.get("known_approximation"):
            entry["known_approximation"] = item["known_approximation"]
            known_approximations.append(entry)
        comparisons.append(entry)
    unexpected_non_match = [item for item in comparisons if "known_approximation" not in item]
    grouped = {(item["query_id"], item["target"], item["concurrency"]): item
               for item in report["performance_summaries"]}
    performance = []
    for query_id, target, concurrency in sorted(grouped):
        if target != "mo":
            continue
        mo = grouped[(query_id, "mo", concurrency)]
        rust = grouped.get((query_id, "rust", concurrency))
        eligible = bool(rust and mo["correctness_eligible"] and rust["correctness_eligible"]
                        and mo["errors"] == 0 and rust["errors"] == 0
                        and mo["batches"] == rust["batches"] == report["parameters"]["repeat"])
        ratios = None
        if eligible:
            ratios = {
                "rust_median_latency_over_mo": mo["median_latency_ns"] and rust["median_latency_ns"] / mo["median_latency_ns"],
                "rust_median_throughput_over_mo": mo["median_throughput_operations_per_second"] and rust["median_throughput_operations_per_second"] / mo["median_throughput_operations_per_second"],
                "rust_mean_cpu_over_mo": mo["mean_container_cpus"] and rust["mean_container_cpus"] / mo["mean_container_cpus"],
            }
        performance.append({"query_id": query_id, "concurrency": concurrency, "eligible_for_comparison": eligible,
                            "mo": mo, "rust": rust, "ratios": ratios})
    storage = {}
    for item in report["storage"]:
        target = storage.setdefault(item["target"], {})
        target[item["phase"]] = {"apparent_bytes": item["apparent_bytes"], "allocated_kib": item["allocated_kib"]}
    storage_delta = {}
    for target, phases in storage.items():
        if set(phases) == {"before", "after"}:
            storage_delta[target] = {key: phases["after"][key] - phases["before"][key]
                                     for key in ["apparent_bytes", "allocated_kib"]}
    return {"schema_version": 1, "run_id": report["run_id"], "workload_sha256": report["workload_sha256"],
            "comparison_status_counts": dict(sorted(statuses.items())), "non_match_comparisons": comparisons,
            "known_approximate_stats_differences": known_approximations,
            "unexpected_non_match_comparisons": unexpected_non_match,
            "performance_skips": report["performance_skips"], "performance": performance,
            "storage_before_after": storage, "storage_delta": storage_delta,
            "development_replacement_line_complete": report["user_development_replacement_line_complete"],
            "full_matrixflow_product_accepted": report["full_matrixflow_product_accepted"]}


def official_selection(evidence):
    summary = json.loads((evidence / "summary.json").read_text())
    selected = []
    skipped = set(summary.get("upstream_skipped_files", []))
    infrastructure = summary.get("file_infrastructure_errors", {})
    for expected in OFFICIAL_FILES:
        records = [item for item in summary.get("files", [])
                   if item["file"].removeprefix("cases/") == expected]
        record = records[0] if len(records) == 1 else None
        strict = bool(record and record["total"] > 0 and record["success"] == record["total"]
                      and record["failed"] == record["ignored"] == record["abnormal"] == 0
                      and expected not in skipped and not infrastructure.get(expected)
                      and not infrastructure.get("cases/" + expected))
        selected.append({"file": expected, "strict_complete": strict, "record": record})
    return {"tester_exit_code": summary.get("tester_exit_code"), "runner_status": summary.get("status"),
            "scope": summary.get("scope"), "selected_files": selected,
            "selected_official_files_accepted": all(item["strict_complete"] for item in selected),
            "full_scope_summary": summary.get("summary"), "timed_out": summary.get("timed_out")}


def run(args):
    label = args.label
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,40}", label):
        raise ValueError("label must be a short lowercase Docker-safe identifier")
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    names = {kind: f"mors-stage103-{label}-{kind}" for kind in ["mo", "rust"]}
    volumes = {kind: f"mors-stage103-{label}-{kind}-data" for kind in ["mo", "rust"]}
    created_containers, created_volumes = [], []
    forwards = []
    result = {"label": label, "status": "blocked", "resources": {"containers": names, "volumes": volumes}}
    write_json(output / "run-state.json", result)
    try:
        if checked(["git", "-C", str(args.mo_source), "rev-parse", "HEAD"]) != MO_SOURCE_EXPECTED:
            raise ValueError("MO source revision differs from upstream/matrixone.toml")
        ensure_absent([("container", name) for name in names.values()]
                      + [("volume", name) for name in volumes.values()])
        protected_before = [container_state(name) for name in PROTECTED_CONTAINERS]
        write_json(output / "protected-containers-before.json", protected_before)
        mo_image = image_metadata(args.mo_image)
        rust_image = image_metadata(args.mors_image)
        mo_binary = binary_sha256(args.mo_image, "/mo-service")
        rust_binary = binary_sha256(args.mors_image, "/usr/local/bin/mors", checksum_file=True)
        mo_version = checked(["docker", "run", "--rm", args.mo_image, "-version"], timeout=60)
        rust_version = checked(["docker", "run", "--rm", args.mors_image, "version"], timeout=60)
        (output / "mo-version.txt").write_text(mo_version + "\n")
        (output / "rust-version.txt").write_text(rust_version + "\n")
        environment = {
            "host": {"platform": platform.platform(), "machine": platform.machine(),
                     "python": platform.python_version(),
                     "model": checked(["sysctl", "-n", "hw.model"]),
                     "logical_cpus": int(checked(["sysctl", "-n", "hw.ncpu"])),
                     "memory_bytes": int(checked(["sysctl", "-n", "hw.memsize"]))},
            "docker": checked(["docker", "info", "--format",
                               "{{.OperatingSystem}} {{.Architecture}} cpus={{.NCPU}} memory={{.MemTotal}} driver={{.Driver}}"]),
            "mo_source_revision": MO_SOURCE_EXPECTED, "mors_source_revision": checked(["git", "rev-parse", "HEAD"], ),
            "mo_image": mo_image, "rust_image": rust_image,
            "mo_binary_sha256": mo_binary, "rust_binary_sha256": rust_binary,
            "workload_sha256": hashlib.sha256(args.workload.read_bytes()).hexdigest(),
            "parquet_sha256": hashlib.sha256((args.workload.parent / "stage103.parquet").read_bytes()).hexdigest(),
            "container_limits": {"cpus": "2", "memory_bytes": 4 * 1024**3, "memory_swap_bytes": 8 * 1024**3},
        }
        write_json(output / "environment.json", environment)
        ports = {"mo": free_port(), "rust": free_port()}
        while ports["rust"] == ports["mo"]:
            ports["rust"] = free_port()
        password = "stage103-synthetic-only"
        env = dict(os.environ, MORS_COMPARE_MO_PASSWORD="111", MORS_COMPARE_RUST_PASSWORD=password)
        fixture = str((args.workload.parent / "stage103.parquet").resolve()) + ":/fixtures/stage103.parquet:ro"
        common = ["docker", "run", "-d", "--cpus", "2", "--memory", str(4 * 1024**3),
                  "--memory-swap", str(8 * 1024**3), "--volume", fixture]
        mo_command = common + ["--name", names["mo"], "--publish", f"127.0.0.1:{ports['mo']}:6001",
                               "--volume", volumes["mo"] + ":/mo-data", args.mo_image]
        rust_command = common + ["--name", names["rust"], "--publish", f"127.0.0.1:{ports['rust']}:6001",
                                 "--volume", volumes["rust"] + ":/var/lib/mors", "--env", "MORS_PASSWORD=" + password,
                                 args.mors_image, "serve", "--data", "/var/lib/mors", "--listen", "0.0.0.0:6001",
                                 "--allow-non-loopback", "--user", "root", "--transaction-isolation", "READ-COMMITTED"]
        for kind, command in [("mo", mo_command), ("rust", rust_command)]:
            container_id = checked(command, timeout=120)
            created_containers.append(names[kind])
            created_volumes.append(volumes[kind])
            result["resources"].setdefault("container_ids", {})[kind] = container_id
        forwards = start_loopback_forwards(ports, output)
        persistence = "RocksDB TransactionDB with synchronous WAL"
        config = {
            "run_id": label,
            "client": {"driver": "github.com/go-sql-driver/mysql", "allow_native_passwords": True,
                       "parse_time": True, "location": "UTC",
                       "charset": "utf8mb4", "timeout_ms": 10000, "read_timeout_ms": 60000,
                       "write_timeout_ms": 60000, "max_allowed_packet": 67108864,
                       "transaction_isolation": "READ-COMMITTED", "timezone": "+00:00"},
            "parameters": {"warmup": args.warmup, "repeat": args.repeat,
                           "operations_per_worker": args.operations, "concurrency": args.concurrency},
            "data_scale_rows": {"tpch.customer": 150, "tpch.lineitem": 6005, "tpch.nation": 25,
                                "tpch.orders": 1500, "tpch.part": 200, "tpch.partsupp": 800,
                                "tpch.supplier": 10, "tpch.region": 5, "stage103_perf.workflow_app": 16,
                                "s99_parquet.loaded": 3},
            "index_definitions": ["official TPCH primary keys from 01_create_table.sql",
                                  "workflow_app PRIMARY KEY(id)",
                                  "workflow_candidate(workspace_id,candidate_id)",
                                  "workflow_list(workspace_id,status,updated_at)"],
            "limitations": ["fresh local image baseline; no existing business database was used",
                            f"MO quickstart DISK-V2 is checksum-free; mo-rust uses {persistence}; power-loss and full-disk recovery were not tested",
                            "MO image commit 10d204b and pinned source f964de9b have no verified complete source correspondence",
                            "cgroup CPU and I/O are before/after deltas; mean CPU uses the resource observation window including sampler overhead; memory.peak is since container start; storage samples are live and non-atomic",
                            "capability scenarios are representative SQL, not complete feature matrices; cross-account subscription, S3 network IO and the full MOI product suite are outside this run",
                            "only queries passing both-target row-value and column-name preflight have performance ratios"],
            "targets": [
                {"name": "mo", "container": names["mo"], "data_path": "/mo-data",
                 "address": f"127.0.0.1:{ports['mo']}", "user": "root", "password_env": "MORS_COMPARE_MO_PASSWORD",
                 "image": args.mo_image, "image_id": mo_image["id"], "version": mo_version,
                 "cpu_limit": "2", "memory_limit_bytes": 4 * 1024**3, "memory_swap_limit_bytes": 8 * 1024**3,
                 "persistence": "quickstart DISK-V2 checksum-free; recovery limits unverified"},
                {"name": "rust", "container": names["rust"], "data_path": "/var/lib/mors",
                 "address": f"127.0.0.1:{ports['rust']}", "user": "root", "password_env": "MORS_COMPARE_RUST_PASSWORD",
                 "image": args.mors_image, "image_id": rust_image["id"], "version": rust_version,
                 "cpu_limit": "2", "memory_limit_bytes": 4 * 1024**3, "memory_swap_limit_bytes": 8 * 1024**3,
                 "persistence": persistence + "; recovery limits unverified"},
            ],
        }
        write_json(output / "targets.json", config)
        readiness_command = [str(args.compare_binary.resolve()), "-workload", str(args.workload.resolve()),
                             "-mo-source", str(args.mo_source.resolve()), "-config", str(output / "targets.json"),
                             "-readiness-only"]
        readiness_exit = run_logged(readiness_command, output / "readiness.log", env=env)
        result["readiness_exit_code"] = readiness_exit
        if readiness_exit == 0:
            marker = "mors.rocks/CURRENT"
            checked(["docker", "exec", names["rust"], "test", "-f", "/var/lib/mors/" + marker])
        if readiness_exit != 0:
            raise RuntimeError(f"target readiness failed with exit {readiness_exit}; see readiness.log")
        # Run the official lifecycle before workloads leave publications or other custom state.
        official = {}
        for kind in ["mo", "rust"]:
            evidence_label = f"{label}-{kind}-official"
            official_command = [sys.executable, str(ROOT / "scripts/mo_regression.py"),
                                "--mo-source", str(args.mo_source.resolve()), "--tester-source", str(args.tester_source.resolve()),
                                "--scope", "benchmark/tpch", "--label", evidence_label,
                                "--fixture-user", "root", "--transaction-isolation", "READ-COMMITTED",
                                "--external-address", f"127.0.0.1:{ports[kind]}",
                                "--external-password-env", "MORS_COMPARE_MO_PASSWORD" if kind == "mo" else "MORS_COMPARE_RUST_PASSWORD",
                                "--external-binary-sha256", mo_binary if kind == "mo" else rust_binary,
                                "--external-image-id", mo_image["id"] if kind == "mo" else rust_image["id"],
                                "--timeout", "600"]
            official_exit = run_logged(official_command, output / f"official-{kind}.log", env=env, timeout=660)
            evidence = ROOT / "target/mo-regression" / evidence_label
            if not evidence.is_dir():
                raise RuntimeError(f"official tester produced no evidence for {kind}")
            destination = output / "official" / kind
            shutil.copytree(evidence, destination)
            official[kind] = {"tester_wrapper_exit_code": official_exit, **official_selection(destination)}
        write_json(output / "official-selected.json", official)
        compare_command = [str(args.compare_binary.resolve()), "-workload", str(args.workload.resolve()),
                           "-mo-source", str(args.mo_source.resolve()), "-config", str(output / "targets.json"),
                           "-output", str(output / "report.json")]
        compare_exit = run_logged(compare_command, output / "compare.log", env=env)
        result["compare_exit_code"] = compare_exit
        for kind in ["mo", "rust"]:
            logs = subprocess.run(["docker", "logs", names[kind]], capture_output=True, text=True)
            (output / f"{kind}-container.log").write_text(logs.stdout + logs.stderr)
            inspected = json.loads(checked(["docker", "container", "inspect", names[kind]]))[0]
            inspected["Config"].pop("Env", None)
            write_json(output / f"{kind}-container-inspect.json", inspected)
        if compare_exit != 0:
            raise RuntimeError(f"comparison runner failed with exit {compare_exit}; see compare.log")
        report = json.loads((output / "report.json").read_text())
        write_json(output / "derived-summary.json", summarize_report(report))
        protected_after = [container_state(name) for name in PROTECTED_CONTAINERS]
        write_json(output / "protected-containers-after.json", protected_after)
        if protected_before != protected_after:
            raise RuntimeError("a pre-existing MO container state changed during the comparison")
        result["status"] = "completed"
        result["official_selected_accepted"] = all(item["selected_official_files_accepted"] for item in official.values())
    except Exception as error:
        result["error"] = f"{type(error).__name__}: {error}"
        raise
    finally:
        stop_loopback_forwards(forwards)
        (output / "colima-ssh-config").unlink(missing_ok=True)
        cleanup = {"containers": created_containers, "volumes": created_volumes, "errors": []}
        for name in reversed(created_containers):
            remove = subprocess.run(["docker", "rm", "-f", name], capture_output=True, text=True)
            if remove.returncode:
                cleanup["errors"].append(remove.stderr.strip())
        for name in reversed(created_volumes):
            remove = subprocess.run(["docker", "volume", "rm", name], capture_output=True, text=True)
            if remove.returncode:
                cleanup["errors"].append(remove.stderr.strip())
        result["cleanup"] = cleanup
        write_json(output / "run-state.json", result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mo-source", type=Path, required=True)
    parser.add_argument("--tester-source", type=Path, default=ROOT / "target/mo-tester")
    parser.add_argument("--workload", type=Path, default=ROOT / "compatibility/workloads/stage103.json")
    parser.add_argument("--compare-binary", type=Path, required=True)
    parser.add_argument("--mors-image", required=True)
    parser.add_argument("--mors-storage", choices=["rocks-sql"], default="rocks-sql")
    parser.add_argument("--mo-image", default="matrixorigin/matrixone:4.2.8")
    parser.add_argument("--label", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--warmup", type=int, default=2)
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--operations", type=int, default=3)
    parser.add_argument("--concurrency", type=lambda value: [int(item) for item in value.split(",")], default=[1, 4])
    args = parser.parse_args()
    if args.warmup < 0 or args.repeat < 1 or args.operations < 1 or not args.concurrency or any(item < 1 for item in args.concurrency):
        parser.error("warmup must be nonnegative; repeat, operations and concurrency must be positive")
    run(args)
    print(f"Evidence: {args.output.resolve()}")


if __name__ == "__main__":
    main()
