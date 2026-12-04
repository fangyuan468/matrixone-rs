#!/usr/bin/env python3
"""Run isolated W4 timing/coverage or inspect normalized records offline.

Live mode requires --fixture-manifest, --baseline-build, --candidate-build,
--client-manifest, --lock-file, --evidence and --gate. Client JSON contains
an immutable ``image_id``. Each build JSON contains ``revision``, ``tree``,
``dirty_sha256``, ``image_id``, GNU ``build_id``, and ``elf``/``symbols``/``source`` objects
with ``path`` and ``sha256``. Paths are relative to their build manifest.
The fixture schema is in w4_evidence.py; live mode additionally requires
``golden_normalized_sha256`` for each of the 22 queries. Docker must use the
colima context and the supplied lock must be the shared benchmark lock.

--records selects offline inspection; it cannot release a gate. Live timing
uses MySQL client wall time, including per-query harness overhead. P1 captures
Q6 scan events in separate diagnostic runs. --mode parent-drift
uses a separate evidence directory and compares clean ancestor/candidate legacy.
--mode q6-count --gate p1 runs only the independent Q6 diagnostic rounds,
including warmup and AB/BA/AB measured pairs and a strict vector control.
Its client wall and cgroup snapshots are diagnostic, not formal timing.
--mode profile --gate profile independently samples Q6 at 999 Hz; it does not
release P1. The historical perf image must already exist locally.
"""
import argparse
from collections import Counter
import csv
import datetime
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import subprocess
import struct
import tempfile
import time
import traceback
import uuid

from w4_evidence import QUERIES, checked_file, digest, load_fixture, make_gate_tables, q6_scan_reduce, reduce_diagnostic_records, result_bytes, scan_events, validate_record

ORDER = ("AB", "BA", "AB")
STRICT_QUERIES = ("q6", "q9", "q15")
PERF_IMAGE = "sha256:34ac3ad9be3f391ce9985ea4923273861e643e32a454feddf128164cdf339d33"
ROW_COUNTS = {"region": 5, "nation": 25, "part": 200000, "supplier": 10000,
              "partsupp": 800000, "customer": 150000, "orders": 1500000, "lineitem": 6001215}


def save(path, value):
    path = Path(path)
    temp = path.with_suffix(path.suffix + ".tmp")
    temp.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n")
    temp.replace(path)


def write_diagnostic_tables(output, tables):
    for query, rows in tables.items():
        path = output / {"q6": "q6-scan.tsv", "q9": "q9-joins.tsv", "q15": "q15-cte.tsv"}[query]
        columns = ("query", "route", "query_id", "round", "arm", "declaration", "status", "raw", "kind", "observation", "gaps")
        with path.open("w", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=columns, delimiter="\t")
            writer.writeheader()
            for row in rows:
                observation = row.get("observation", {})
                details = [("scan", observation)] if query == "q6" else []
                if query == "q9":
                    details = [("join", item) for item in observation.get("joins", [])]
                if query == "q15":
                    details = [("consumer", item) for item in observation.get("consumer_closes", []) + observation.get("cursor_closes", [])]
                    details += [("stage", item) for item in observation.get("stage_cpu", {}).values()]
                    details += [("physical_scan", item) for item in observation.get("physical_scans", [])]
                if not details:
                    details = [("unavailable", observation)]
                for kind, item in details:
                    result = {**row, "kind": kind, "observation": item}
                    writer.writerow({key: json.dumps(value, ensure_ascii=False, sort_keys=True) if isinstance(value, (dict, list)) else value for key, value in result.items()})


def run_command(args):
    return subprocess.check_output(args, text=True, stderr=subprocess.STDOUT).strip()


def gnu_build_id(notes):
    # readelf identifies the owner separately from the description; Go notes
    # must never be accepted as a GNU build ID.
    match = re.search(r"(?ms)^\s*GNU\s+0x[0-9a-fA-F]+\s+NT_GNU_BUILD_ID\b[^\n]*\n\s*Build ID:\s*([0-9a-f]+)\s*$", notes)
    if not match:
        raise ValueError("missing GNU build ID")
    return match.group(1)


def validate_build(path, run=run_command, label=None):
    path = Path(path).resolve()
    build = json.loads(path.read_text())
    if not re.fullmatch(r"[0-9a-f]{40}", build["revision"]):
        raise ValueError("build revision must be a full commit")
    if not re.fullmatch(r"[0-9a-f]{40}", build["tree"]):
        raise ValueError("build tree must be a full Git tree")
    if not re.fullmatch(r"[0-9a-f]{64}", build["dirty_sha256"]):
        raise ValueError("build dirty SHA-256 missing")
    tree = run(["git", "-C", str(Path(__file__).resolve().parents[1]), "rev-parse", build["revision"] + "^{tree}"])
    if tree != build["tree"]:
        raise ValueError("build commit tree mismatch")
    source_path = checked_file(path.parent, build["source"], "build source")
    source = json.loads(source_path.read_text())
    empty = hashlib.sha256(b"").hexdigest()
    if (source.get("revision") != build["revision"] or source.get("tree") != build["tree"]
            or source.get("tracked_diff_sha256") != empty or source.get("new_file_sha256") != {}
            or build["dirty_sha256"] != empty):
        raise ValueError("build source must match a clean committed tree")
    with tempfile.TemporaryDirectory() as tmp:
        archive = Path(tmp) / "source.tar"
        run(["git", "-C", str(Path(__file__).resolve().parents[1]), "archive", "--output", str(archive), build["revision"]])
        if digest(archive) != source.get("archive_sha256"):
            raise ValueError("build source archive mismatch")
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", build["image_id"]):
        raise ValueError("image must be identified by immutable image ID")
    elf = checked_file(path.parent, build["elf"], "ELF")
    symbols = checked_file(path.parent, build["symbols"], "symbols")
    readelf = shutil.which("readelf") or shutil.which("aarch64-linux-gnu-readelf") or "readelf"
    for binary in (elf, symbols):
        header = run([readelf, "-h", str(binary)])
        if "ELF64" not in header or "AArch64" not in header:
            raise ValueError("not a Linux arm64 ELF")
        notes = run([readelf, "-n", str(binary)])
        if gnu_build_id(notes) != build["build_id"]:
            raise ValueError("ELF build ID mismatch")
    if not any(re.search(r"\bFUNC\b", line) and not re.search(r"\bUND\b", line)
               and ("mors_kernel" in line or "mors_bridge" in line)
               for line in run([readelf, "-sW", str(symbols)]).splitlines()):
        raise ValueError("symbol artifact has no function symbols")
    observed = run(["docker", "image", "inspect", "--format",
                    '{{.Id}} {{.Os}}/{{.Architecture}} {{index .Config.Labels "org.opencontainers.image.revision"}}',
                    build["image_id"]]).split()
    if observed != [build["image_id"], "linux/arm64", build["revision"]]:
        raise ValueError("image ID, platform or revision mismatch")
    label_flags = ["--label", label] if label else []
    actual = run(["docker", "run", "--rm", "--pull=never", "--network", "none", *label_flags, "--entrypoint",
                  "sha256sum", build["image_id"], "/usr/local/bin/mors"]).split()
    if not actual or actual[0] != build["elf"]["sha256"]:
        raise ValueError("image ELF differs from manifest")
    build["validated_source"] = source
    return build


def validate_pair(left, right):
    for key in ("revision", "tree", "dirty_sha256", "build_id"):
        if left[key] != right[key]:
            raise ValueError(f"paired builds differ: {key}")
    if left["elf"]["sha256"] != right["elf"]["sha256"]:
        raise ValueError("paired builds have different ELFs")


def verify_rounds(records, fixture, fixture_root, evidence_root, targets):
    errors = []
    seen = set()
    totals = {}
    sequence = []
    for item in records:
        key = (item.get("round"), item.get("arm"), item.get("phase"), item.get("query"))
        if key in seen:
            errors.append(f"duplicate record {key}")
        seen.add(key)
        issues = validate_record(item, fixture, fixture_root, evidence_root, targets)
        errors.extend(f"{key}: {issue}" for issue in issues)
        round_no, arm, phase, query = key
        suite = (round_no, arm, phase)
        if not sequence or sequence[-1] != suite:
            sequence.append(suite)
        if phase == "measured" and isinstance(item.get("seconds"), (int, float)):
            totals[suite] = totals.get(suite, 0) + item["seconds"]
    expected = []
    for round_no, order in [(0, "AB"), *enumerate(ORDER, 1)]:
        for arm in order:
            for phase in ("warmup", "measured"):
                expected.append((round_no, arm, phase))
                for query in QUERIES:
                    if (round_no, arm, phase, query) not in seen:
                        errors.append(f"missing {round_no}/{arm}/{phase}/{query}")
    if sequence != expected:
        errors.append("suite order differs from AB/BA/AB with warmup before measurement")
    for suite in expected:
        actual_queries = [item.get("query") for item in records
                          if (item.get("round"), item.get("arm"), item.get("phase")) == suite]
        if actual_queries != list(QUERIES):
            errors.append(f"query order or coverage differs for {suite}")
    if len(records) != 4 * 2 * 2 * len(QUERIES):
        errors.append("wrong number of query records")
    return {"passed": not errors, "errors": errors,
            "query_seconds_total": {"/".join(map(str, k)): v for k, v in totals.items()}}


def run_pair(config, execute, cleanup):
    """Run the prescribed order with an injected service owner.

    The owner supplies a complete suite and owns container lifecycle; all partial
    records are persisted before advancing. No backend is installed by the CLI.
    """
    output = Path(config["evidence"])
    output.mkdir(parents=True, exist_ok=False)
    records = []
    report = {"status": "running", "rounds": [], "errors": []}
    save(output / "run.json", report)
    try:
        with Path(config["lock_file"]).open("rb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            try:
                for number, order in [(0, "AB"), *enumerate(ORDER, 1)]:
                    for arm in order:
                        start = time.monotonic()
                        for phase in ("warmup", "measured"):
                            phase_start = time.monotonic()
                            for query in QUERIES:
                                record = {"round": number, "arm": arm, "phase": phase, "query": query}
                                try:
                                    record.update(execute(record, output))
                                except BaseException as exc:
                                    record.update(exit=None, error=repr(exc))
                                    records.append(record)
                                    save(output / "records.json", records)
                                    raise
                                records.append(record)
                                save(output / "records.json", records)
                                if record.get("exit") != 0:
                                    raise RuntimeError(f"failed query: {number}/{arm}/{phase}/{query}")
                            report["rounds"].append({"round": number, "arm": arm, "phase": phase,
                                                     "wall_seconds": time.monotonic() - phase_start})
                            save(output / "run.json", report)
                        report.setdefault("arm_wall_seconds", []).append({"round": number, "arm": arm,
                                                                         "wall_seconds": time.monotonic() - start})
                report["status"] = "completed_unverified"
            finally:
                cleanup()
    except BaseException:
        report["status"] = "failed"
        report["errors"].append(traceback.format_exc())
    finally:
        save(output / "run.json", report)
    return report


def utc_now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat().replace("+00:00", "Z")


def route_from_events(text, query_id, *, allow_batch_fallback=True):
    """Prefer execution events to metadata probes for the same statement."""
    if not query_id:
        return None, []
    witnesses = []
    routes = set()
    batch_fallbacks = []
    for line in text.splitlines():
        if query_id not in line:
            continue
        match = re.search(r'\bquery_id="?' + re.escape(query_id) + r'"?(?=\s).*\broute=(legacy|vector)\b', line)
        if match and re.search(r"\bmors_exec\b", line):
            routes.add(match.group(1))
            witnesses.append(line)
        elif allow_batch_fallback and '"event":"batch_fallback"' in line and re.search(
                r'"query_id"\s*:\s*"?' + re.escape(query_id) + r'"?(?:[,}])', line):
            batch_fallbacks.append(line)
    if not routes and batch_fallbacks:
        return "legacy", batch_fallbacks
    return (next(iter(routes)) if len(routes) == 1 else None), witnesses


def route_operators(events, query_id):
    if not query_id:
        return []
    identity = re.compile(r'\bquery_id="?' + re.escape(query_id) + r'"?(?=\s)')
    return [match.group(1) for line in events.splitlines() if identity.search(line) and re.search(r"\bmors_exec\b", line)
            if (match := re.search(r"\boperator=([a-zA-Z0-9_]+)\b", line))]


class DockerOwner:
    """Own only uniquely labelled temporary resources, never unrelated services.

    ``invoke`` is injectable for tests; manifests contain data, never commands.
    """
    def __init__(self, fixture, fixture_root, builds, client, output, invoke=subprocess.run):
        self.fixture, self.root, self.builds = fixture, Path(fixture_root), builds
        self.client, self.output, self.invoke = client, Path(output), invoke
        self.token = uuid.uuid4().hex
        self.prefix = "w4-" + self.token[:16]
        self.label = "w4.owner=" + self.token
        self.network = self.prefix + "-net"
        self.volumes = {a: self.prefix + "-" + a.lower() for a in "AB"}
        self.db = self.prefix + "-db"
        self.mysql = self.prefix + "-mysql"
        password = secrets.token_hex(16)
        self.env = dict(os.environ, MORS_PASSWORD=password, MYSQL_PWD=password)
        self.created = []
        self.started = False
        self.counter = 0

    def command(self, args, *, data=None, timeout=60, check=True, binary=False):
        args = list(map(str, args))
        record = {"time": utc_now(), "argv": args}
        try:
            result = self.invoke(args, input=data, capture_output=True, text=not binary,
                                 timeout=timeout, env=self.env)
            record["exit"] = result.returncode
            if check and result.returncode:
                raise RuntimeError(f"command failed ({result.returncode}): {args[:3]}: {result.stderr[-1000:]}")
            return result
        except BaseException as exc:
            record["error"] = repr(exc)
            raise
        finally:
            with (self.output / "commands.jsonl").open("a") as stream:
                stream.write(json.dumps(record) + "\n")

    def docker(self, *args, **kwargs):
        return self.command(["docker", *args], **kwargs)

    def text(self, *args, **kwargs):
        return self.docker(*args, **kwargs).stdout.strip()

    def foreign(self):
        lines = self.text("ps", "--filter", "status=running", "--format", "{{json .}}").splitlines()
        return [item for line in lines if (item := json.loads(line))
                and self.label not in item.get("Labels", "").split(",")]

    def foreign_events(self, start, end, margin_seconds=0):
        if margin_seconds:
            margin = datetime.timedelta(seconds=margin_seconds)
            start = (datetime.datetime.fromisoformat(start.replace("Z", "+00:00")) - margin).isoformat()
            end = (datetime.datetime.fromisoformat(end.replace("Z", "+00:00")) + margin).isoformat()
        events = self.text("events", "--since", start, "--until", end, "--filter", "type=container",
                           "--filter", "event=start", "--filter", "event=unpause",
                           "--format", "{{json .Actor.Attributes}}")
        return [item for line in events.splitlines() if (item := json.loads(line))
                and item.get("w4.owner") != self.token]

    def preflight(self):
        if self.text("context", "show") != "colima":
            raise RuntimeError("this runner requires the colima Docker context")
        free = shutil.disk_usage(self.output).free
        vm_df = self.command(["colima", "ssh", "--", "df", "-Pk", "/var/lib/docker"]).stdout
        lines = vm_df.splitlines()
        if len(lines) < 2:
            raise RuntimeError("cannot read VM docker free space")
        vm_kb = int(lines[-1].split()[3])
        clock_start = time.time()
        vm_clock = int(self.command(["colima", "ssh", "--", "date", "-u", "+%s"]).stdout.strip())
        clock_end = time.time()
        clock_skew_bound = abs(vm_clock - (clock_start + clock_end) / 2) + (clock_end - clock_start) / 2
        foreign = self.foreign()
        snapshot = {"host_free_bytes": free, "vm_df": vm_df, "foreign_containers": foreign,
                    "docker_info": self.text("info", "--format", "{{.Architecture}} {{.NCPU}} {{.MemTotal}}"),
                    "uptime": self.command(["uptime"]).stdout, "vm_clock_skew_bound_seconds": clock_skew_bound}
        save(self.output / "preflight.json", snapshot)
        if free < 48 * 1024**3 or vm_kb < 5 * 1024**2:
            raise RuntimeError("insufficient host or VM disk space")
        if foreign:
            raise RuntimeError("exclusive benchmark window unavailable")
        if clock_skew_bound > 2:
            raise RuntimeError("host/VM clock skew too large for container-event coverage")

    def create(self):
        info = self.text("image", "inspect", "--format", "{{.Id}} {{.Os}}/{{.Architecture}}", self.client).split()
        if info != [self.client, "linux/arm64"]:
            raise RuntimeError("client image ID or platform mismatch")
        self.created.append(("network", self.network))
        self.text("network", "create", "--internal", "--label", self.label, self.network)
        for volume in self.volumes.values():
            self.created.append(("volume", volume))
            self.text("volume", "create", "--label", self.label, volume)
        for arm in "AB":
            self.boot(arm, "legacy", False)
            ddl = (self.root / self.fixture["ddl"]["path"]).read_text()
            self.sql(ddl, None, "setup-" + arm + "-ddl", timeout=900)
            for table in ROW_COUNTS:
                sql = (f"LOAD DATA INFILE '/tpch-data/{table}.tbl' INTO TABLE tpch_1g.{table} "
                       "FIELDS TERMINATED BY '|' LINES TERMINATED BY '\\n' parallel 'true';")
                self.sql(sql, None, "setup-" + arm + "-" + table, timeout=1800)
            last, stable = None, 0
            for _ in range(15):
                time.sleep(2)
                point = self.text("exec", self.db, "sh", "-c",
                                  "du -sb /var/lib/mors/column-objects; find /var/lib/mors/column-objects -name '*.mobj' | wc -l")
                with (self.output / f"seal-{arm}.jsonl").open("a") as stream:
                    stream.write(json.dumps({"time": utc_now(), "state": point}) + "\n")
                stable = stable + 1 if point == last and int(point.splitlines()[-1]) > 0 else 0
                if stable >= 2:
                    break
                last = point
            if stable < 2:
                raise RuntimeError("column object seal did not stabilize")
            counts = {}
            for table, expected in ROW_COUNTS.items():
                result = self.sql(f"SELECT COUNT(*) FROM tpch_1g.{table};", None,
                                  "count-" + arm + "-" + table, columns=False)
                counts[table] = int(result.stdout.strip())
                if counts[table] != expected:
                    raise RuntimeError(f"{table} fixture row count mismatch")
            save(self.output / f"row-counts-{arm}.json", counts)
            self.stop()

    def boot(self, arm, mode, diagnostic, *, scan_diagnostic=False, detail_diagnostic=False, q15_diagnostic=False):
        build = self.builds[arm]
        flags = ["--pull=never", "--label", self.label, "--network", self.network]
        mounts = []
        for name, spec in sorted(self.fixture["seed"].items()):
            mounts += ["-v", f"{(self.root / spec['path']).resolve()}:/tpch-data/{name}:ro"]
        diag_names = {"MORS_EXEC_ROUTE_TRACE", "MORS_BATCH_TELEMETRY"} if diagnostic else set()
        if q15_diagnostic:
            diag_names.discard("MORS_BATCH_TELEMETRY")
            diag_names.update(("MORS_SCAN_DIAGNOSTIC", "MORS_CTE_TELEMETRY"))
        if scan_diagnostic:
            diag_names.add("MORS_SCAN_DIAGNOSTIC")
        if detail_diagnostic:
            diag_names.add("MORS_CTE_TELEMETRY")
            if not q15_diagnostic:
                diag_names.add("MORS_JOIN_EVENTS")
        diag = [item for name in sorted(diag_names) for item in ("-e", name + "=1")]
        self.created.append(("container", self.db))
        self.text("run", "-d", *flags, "--name", self.db, "--network-alias", "db", "--cpus", "2",
                  "--memory", "4g", "--memory-swap", "4g", "-e", "TZ=UTC", "-e", "MORS_PASSWORD",
                  "-e", "MORS_PARALLEL_WORKERS=2", "-e", "MORS_EXEC_ENGINE=" + mode, *diag,
                  "-v", self.volumes[arm] + ":/var/lib/mors", *mounts, build["image_id"],
                  "serve", "--data", "/var/lib/mors", "--listen", "0.0.0.0:6001", "--allow-non-loopback",
                  "--user", "root", "--max-connections", "64", "--transaction-isolation", "REPEATABLE-READ")
        self.created.append(("container", self.mysql))
        self.text("run", "-d", *flags, "--name", self.mysql, "--cpus", "2", "--memory", "2g",
                  "--memory-swap", "2g", "--entrypoint", "sleep", "-e", "MYSQL_PWD", self.client, "infinity")
        for _ in range(45):
            probe = self.mysql_command("SELECT 1;", None, False, timeout=10, check=False)
            if probe.returncode == 0 and probe.stdout.strip() == "1":
                break
            time.sleep(1)
        else:
            raise RuntimeError("SQL service did not become ready")
        info = json.loads(self.text("inspect", self.db, "--format",
            '{"image":{{json .Image}},"cpus":{{.HostConfig.NanoCpus}},"memory":{{.HostConfig.Memory}},'
            '"swap":{{.HostConfig.MemorySwap}},"user":{{json .Config.User}},'
            '"env":{{json .Config.Env}},"state":{{json .State.Status}},"oom":{{.State.OOMKilled}}}'))
        allowed_env = {"MORS_EXEC_ENGINE", "MORS_PARALLEL_WORKERS", "TZ", "MORS_EXEC_ROUTE_TRACE",
                       "MORS_BATCH_TELEMETRY", "MORS_BATCH_OPERATOR_TRACE", "MORS_JOIN_DIAG", "MORS_TEST_PARALLEL_DIAG",
                       "MORS_SCAN_DIAGNOSTIC", "MORS_JOIN_EVENTS", "MORS_CTE_TELEMETRY"}
        full_env = info.pop("env")
        selected = [value for value in full_env if value.partition("=")[0] in allowed_env]
        enabled_diagnostics = {value.partition("=")[0] for value in full_env
                               if value.startswith("MORS_") and value.partition("=")[2] not in ("", "0")
                               and re.search(r"TRACE|DIAG|TELEMETRY|PROFILE|COUNTER|EVENTS", value.partition("=")[0])}
        expected_env = {"MORS_EXEC_ENGINE=" + mode, "MORS_PARALLEL_WORKERS=2", "TZ=UTC"}
        expected_env |= {name + "=1" for name in diag_names}
        if (info["image"] != build["image_id"] or info["cpus"] != 2_000_000_000
                or info["memory"] != 4 * 1024**3 or info["swap"] != 4 * 1024**3
                or info["state"] != "running" or info["oom"] or set(selected) != expected_env
                or enabled_diagnostics != diag_names):
            raise RuntimeError("runtime image, limits, diagnostics or state mismatch")
        actual_sha = self.text("exec", self.db, "sha256sum", "/usr/local/bin/mors").split()[0]
        if actual_sha != build["elf"]["sha256"]:
            raise RuntimeError("running container ELF differs from build")
        with tempfile.TemporaryDirectory(dir=self.output) as tmp:
            binary = Path(tmp) / "mors"
            self.docker("cp", self.db + ":/usr/local/bin/mors", str(binary))
            if digest(binary) != actual_sha:
                raise RuntimeError("copied runtime ELF differs from running ELF")
            readelf = shutil.which("readelf") or shutil.which("aarch64-linux-gnu-readelf") or "readelf"
            runtime_id = gnu_build_id(self.command([readelf, "-n", str(binary)]).stdout)
            if runtime_id != build["build_id"]:
                raise RuntimeError("running GNU build ID mismatch")
        isolation = self.mysql_command("SELECT @@transaction_isolation;", None, False).stdout.strip()
        if isolation != "REPEATABLE-READ":
            raise RuntimeError("transaction isolation mismatch")
        self.counter += 1
        save(self.output / f"runtime-{self.counter}.json", {**info, "env": selected, "elf_sha256": actual_sha,
             "gnu_build_id": runtime_id, "isolation": isolation, "arm": arm, "mode": mode, "diagnostic": diagnostic})
        self.started = True

    def mysql_command(self, sql, database="tpch_1g", columns=True, timeout=900, check=True):
        args = ["exec", "-i", self.mysql, "mysql", "-hdb", "-P6001", "-uroot", "--batch"]
        if database:
            args += ["-D", database]
        if not columns:
            args.append("--skip-column-names")
        return self.docker(*args, data=sql + "\n", timeout=timeout, check=check)

    def sql(self, sql, database, name, columns=True, timeout=900):
        dest = self.output / "raw" / name
        dest.mkdir(parents=True, exist_ok=False)
        (dest / "statement.sql").write_text(sql)
        start = time.monotonic()
        try:
            result = self.mysql_command(sql, database, columns, timeout, check=False)
            (dest / "stdout.tsv").write_text(result.stdout)
            (dest / "stderr.log").write_text(result.stderr)
            save(dest / "status.json", {"exit": result.returncode, "seconds": time.monotonic() - start})
            if result.returncode:
                raise RuntimeError(f"SQL failed: {name} exit={result.returncode}")
            return result
        except subprocess.TimeoutExpired as exc:
            def as_text(value):
                return value.decode(errors="replace") if isinstance(value, bytes) else (value or "")
            (dest / "stdout.tsv").write_text(as_text(exc.stdout))
            (dest / "stderr.log").write_text(as_text(exc.stderr))
            save(dest / "status.json", {"exit": None, "timeout": True, "seconds": time.monotonic() - start})
            raise
        except BaseException as exc:
            if not (dest / "status.json").exists():
                save(dest / "status.json", {"exit": None, "error": repr(exc), "seconds": time.monotonic() - start})
            raise

    def cgroup(self, name):
        result = self.docker("exec", self.db, "sh", "-c",
            'for f in cpu.max cpu.stat memory.max memory.swap.max memory.current memory.peak memory.events io.stat cpu.pressure io.pressure memory.pressure; do if [ -r /sys/fs/cgroup/$f ]; then echo "[$f]"; cat /sys/fs/cgroup/$f; fi; done')
        (self.output / name).write_text(result.stdout)
        sections = {}
        current = None
        for line in result.stdout.splitlines():
            if line.startswith("[") and line.endswith("]"):
                current = line[1:-1]
                sections[current] = []
            elif current:
                sections[current].append(line)
        required = {"cpu.max", "cpu.stat", "memory.max", "memory.swap.max", "memory.current", "memory.peak",
                    "memory.events", "io.stat", "cpu.pressure", "io.pressure", "memory.pressure"}
        if not required <= sections.keys():
            raise RuntimeError("required cgroup v2 resource counters unavailable")
        quota, period = map(int, sections["cpu.max"][0].split())
        if quota != 2 * period or sections["memory.max"] != [str(4 * 1024**3)] or sections["memory.swap.max"] != ["0"]:
            raise RuntimeError("actual cgroup limits differ from 2 CPU / 4 GiB / no swap")

    def logs(self):
        result = self.docker("logs", "--timestamps", self.db, check=False, timeout=300)
        if result.returncode:
            raise RuntimeError("cannot read service logs")
        return result.stdout + result.stderr

    def collect_scan(self, qid, path):
        def save_failed_read(stdout, stderr):
            for stream, data in (("stdout", stdout), ("stderr", stderr)):
                if data is not None:
                    path.with_suffix(".read-error." + stream).write_bytes(data)

        deadline = time.monotonic() + 10
        while True:
            try:
                result = self.docker("logs", "--timestamps", self.db, binary=True, check=False,
                                     timeout=max(0.05, deadline - time.monotonic()))
            except subprocess.TimeoutExpired as exc:
                save_failed_read(exc.stdout, exc.stderr)
                raise
            if result.returncode:
                save_failed_read(result.stdout, result.stderr)
                raise RuntimeError(f"cannot read scan Docker logs, exit {result.returncode}")
            raw = result.stdout + result.stderr
            path.write_bytes(raw)
            if not qid:
                raise ValueError("missing scan query ID")
            try:
                return scan_events(raw, qid)
            except ValueError:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.05)

    def collect_detail(self, query, qid, path):
        if not qid or query not in ("q9", "q15"):
            raise ValueError("missing detail query identity")
        prefix = "mors_join" if query == "q9" else "mors_cte"
        terminal = re.compile(rf"(?:^| ){prefix} query_id={re.escape(qid)} role=terminal(?: |$)")
        deadline = time.monotonic() + 10
        while True:
            try:
                result = self.docker("logs", "--timestamps", self.db, binary=True, check=False,
                                     timeout=max(0.05, deadline - time.monotonic()))
            except subprocess.TimeoutExpired as exc:
                for stream, data in (("stdout", exc.stdout), ("stderr", exc.stderr)):
                    if data is not None:
                        path.with_suffix(".read-error." + stream).write_bytes(data)
                raise
            raw = result.stdout + result.stderr
            path.write_bytes(raw)
            if result.returncode:
                raise RuntimeError(f"cannot read detail logs, exit {result.returncode}")
            if terminal.search(raw.decode("utf-8", errors="replace")):
                return
            if time.monotonic() >= deadline:
                raise ValueError("missing detail terminal")
            time.sleep(0.05)

    def stop(self):
        errors = []
        if ("container", self.db) in self.created:
            try:
                (self.output / f"service-{self.counter}.log").write_text(self.logs())
            except Exception as exc:
                errors.append(f"service logs: {exc}")
        for name in (self.mysql, self.db):
            try:
                self.remove("container", name)
            except Exception as exc:
                errors.append(f"container {name}: {exc}")
        self.started = False
        if errors:
            raise RuntimeError("service stop failed: " + "; ".join(errors))

    def remove(self, kind, name):
        item = (kind, name)
        if item not in self.created:
            return
        result = self.docker("inspect" if kind == "container" else kind,
                             *([] if kind == "container" else ["inspect"]), name, "--format",
                             '{{index .Config.Labels "w4.owner"}}' if kind == "container"
                             else '{{index .Labels "w4.owner"}}', check=False)
        if result.returncode:
            if re.search(r"\bno such (?:container|object|volume|network)(?::|\s*$)", result.stderr, re.I):
                self.created.remove(item)
                return
            raise RuntimeError(f"cannot inspect {kind} before cleanup: {name}")
        label = result.stdout.strip()
        if label != self.token:
            raise RuntimeError(f"refusing to remove unowned {kind}: {name}")
        if kind == "container":
            self.text("rm", "-f", name)
        else:
            self.text(kind, "rm", name)
        self.created.remove(item)

    def cleanup(self):
        errors = []
        if ("container", self.db) in self.created:
            try:
                (self.output / f"failure-service-{self.counter}.log").write_text(self.logs())
            except Exception as exc:
                (self.output / "failure-service-log-error.txt").write_text(repr(exc) + "\n")
        # Includes an interrupted --rm fingerprint container; only our label is eligible.
        try:
            found = self.text("ps", "-a", "--filter", "label=" + self.label, "--format", "{{.Names}}")
            for name in found.splitlines():
                if ("container", name) not in self.created:
                    self.created.append(("container", name))
        except Exception as exc:
            errors.append(f"cannot enumerate owned containers: {exc}")
        for kind, name in list(reversed(self.created)):
            try:
                self.remove(kind, name)
            except Exception as exc:
                errors.append(f"{kind} {name}: {exc}")
        save(self.output / "cleanup.json", {"remaining": self.created, "errors": errors})
        if errors:
            raise RuntimeError("resource cleanup failed: " + "; ".join(errors))


def check_result(fixture, root, query, stdout):
    spec = fixture["queries"][query]
    actual = result_bytes(stdout.encode(), spec["order"])
    golden = result_bytes((root / spec["golden"]).read_bytes(), spec["order"])
    if actual != golden:
        raise RuntimeError(f"{query} differs from frozen result")
    return hashlib.sha256(actual).hexdigest()


def read_statement(fixture, root, query):
    spec = fixture["queries"][query]
    raw = (root / spec["sql"]).read_bytes()
    if hashlib.sha256(raw).hexdigest() != spec["sql_sha256"]:
        raise RuntimeError(f"{query} SQL changed during run")
    return raw.decode("utf-8")


def query_id(stdout):
    lines = stdout.splitlines()
    if len(lines) < 2 or lines[-2].strip() != "last_query_id()":
        return None
    try:
        return str(uuid.UUID(lines[-1].strip()))
    except ValueError:
        return None


def profile_raw_perf(path, destination):
    """Validate little-endian perf.data attributes, target mappings and loss records."""
    evidence = {"attributes": [], "record_counts": {}, "lost_records": [], "throttle_records": [], "target_mmaps": [],
                "target_ip_samples": [], "samples": 0}
    try:
        size = path.stat().st_size
        with path.open("rb") as stream:
            def read_at(offset, count):
                if offset < 0 or count < 0 or offset + count > size:
                    raise ValueError("perf.data section outside file")
                stream.seek(offset)
                value = stream.read(count)
                if len(value) != count:
                    raise ValueError("truncated perf.data")
                return value
            header = read_at(0, 104)
            if header[:8] != b"PERFILE2":
                raise ValueError("unsupported perf.data magic or byte order")
            header_size, entry_size, attr_off, attr_len, data_off, data_len = struct.unpack_from("<6Q", header, 8)
            if header_size < 104 or entry_size < 80 or attr_len == 0 or attr_len % entry_size:
                raise ValueError("invalid perf.data attribute section")
            read_at(attr_off, attr_len)
            if data_off + data_len > size:
                raise ValueError("invalid perf.data event section")
            cpu_ids, cpu_type = set(), None
            for off in range(attr_off, attr_off + attr_len, entry_size):
                raw = read_at(off, entry_size)
                typ, attr_size, config, freq, sample_type, read_format, flags = struct.unpack_from("<IIQQQQQ", raw)
                ids_off, ids_size = struct.unpack_from("<QQ", raw, entry_size - 16)
                if attr_size < 48 or attr_size > entry_size - 16 or ids_size % 8:
                    raise ValueError("invalid perf event attribute")
                ids_raw = read_at(ids_off, ids_size)
                ids = list(struct.unpack("<" + "Q" * (ids_size // 8), ids_raw))
                entry = {"offset": off, "type": typ, "config": config, "sample_freq": freq,
                         "freq_mode": bool(flags & (1 << 10)), "exclude_kernel": bool(flags & (1 << 5)),
                         "exclude_user": bool(flags & (1 << 4)), "exclude_hv": bool(flags & (1 << 6)),
                         "sample_type": sample_type, "read_format": read_format, "flags": flags,
                         "ids": ids, "raw_hex": raw.hex()}
                evidence["attributes"].append(entry)
                if typ == 1 and config == 0:
                    if (cpu_type is not None or freq != 999 or not entry["freq_mode"] or entry["exclude_user"]
                            or not entry["exclude_kernel"] or not entry["exclude_hv"] or not ids):
                        raise ValueError("cpu-clock event is not verified 999 Hz user frequency")
                    if sample_type & 0x43 != 0x43:
                        raise ValueError("perf samples lack IP, TID or event ID")
                    cpu_type, cpu_ids = sample_type, set(ids)
                elif (typ, config) != (1, 9):
                    raise ValueError("unexpected perf event attribute")
            if cpu_type is None:
                raise ValueError("missing cpu-clock event attribute")
            offset, end = data_off, data_off + data_len
            while offset < end:
                typ, misc, record_size = struct.unpack("<IHH", read_at(offset, 8))
                if record_size < 8 or offset + record_size > end:
                    raise ValueError("invalid perf event record length")
                payload = read_at(offset + 8, record_size - 8)
                key = str(typ)
                evidence["record_counts"][key] = evidence["record_counts"].get(key, 0) + 1
                if typ in (2, 13):
                    need = 16 if typ == 2 else 8
                    if len(payload) < need:
                        raise ValueError("truncated perf lost record")
                    lost = struct.unpack_from("<Q", payload, 8 if typ == 2 else 0)[0]
                    evidence["lost_records"].append({"offset": offset, "type": typ, "lost": lost,
                                                      "raw_hex": (struct.pack("<IHH", typ, misc, record_size) + payload).hex()})
                elif typ in (5, 6):
                    evidence["throttle_records"].append({"offset": offset, "type": typ,
                        "raw_hex": (struct.pack("<IHH", typ, misc, record_size) + payload).hex()})
                elif typ == 10 and len(payload) >= 65:
                    pid, tid, start, length, pgoff = struct.unpack_from("<IIQQQ", payload)
                    prot, _flags = struct.unpack_from("<II", payload, 56)
                    name = payload[64:].split(b"\0", 1)[0]
                    if pid == 1 and prot & 4 and name == b"/usr/local/bin/mors":
                        evidence["target_mmaps"].append({"offset": offset, "pid": pid, "tid": tid,
                            "start": start, "length": length, "pgoff": pgoff, "prot": prot,
                            "raw_hex": (struct.pack("<IHH", typ, misc, record_size) + payload).hex()})
                elif typ == 9:
                    pos = 8 if cpu_type & (1 << 16) else 0
                    if len(payload) < pos + 16:
                        raise ValueError("truncated perf sample")
                    ip, pid, tid = struct.unpack_from("<QII", payload, pos)
                    pos += 16
                    pos += 8 * bool(cpu_type & (1 << 2))  # TIME
                    pos += 8 * bool(cpu_type & (1 << 3))  # ADDR
                    if len(payload) < pos + 8:
                        raise ValueError("truncated perf sample event ID")
                    event_id = struct.unpack_from("<Q", payload, pos)[0]
                    if pid != 1 or event_id not in cpu_ids:
                        raise ValueError("perf sample PID or event ID mismatch")
                    evidence["samples"] += 1
                    for mapping in evidence["target_mmaps"]:
                        if mapping["start"] <= ip < mapping["start"] + mapping["length"]:
                            if len(evidence["target_ip_samples"]) < 10:
                                evidence["target_ip_samples"].append({"offset": offset, "ip": ip, "pid": pid,
                                                                      "tid": tid, "event_id": event_id})
                            break
                offset += record_size
            if (not evidence["samples"] or not evidence["target_mmaps"] or not evidence["target_ip_samples"]
                    or evidence["throttle_records"] or any(item["lost"] for item in evidence["lost_records"])):
                raise ValueError("missing target samples/mapping, throttled or raw lost samples")
        return evidence
    finally:
        save(destination / "perf-raw-validation.json", evidence)


def profile_stacks(stacks, record_log, destination):
    """Keep complete unknown samples; require attributable target frames and count parity."""
    (destination / "unattributed-stacks.perf").write_text(stacks)
    (destination / "matched-stacks.perf").write_text("")
    blocks = [block for block in re.split(r"\n\s*\n", stacks.strip()) if block.strip()]
    matched, unknown = [], []
    multi_frame, application = 0, 0
    for block in blocks:
        lines = block.splitlines()
        header = re.match(r"^\S+\s+(\d+)/(\d+)\s+\d+\.\d+:\s+cpu-clock:u:", lines[0])
        if not header or header.group(1) != "1":
            raise ValueError("sample header or target PID mismatch")
        frames = [line for line in lines[1:] if re.search(r"\(/usr/local/bin/mors\)$", line)]
        resolved = any(not re.search(r"\[unknown\]|\?\?", line) for line in frames)
        multi_frame += len(lines[1:]) >= 2
        application += any(re.search(r"mors_kernel|mors_bridge|main\.main|mors_perf_spin", line) for line in frames)
        if resolved:
            matched.append(block)
        if not resolved or any(re.search(r"\[unknown\]|\?\?", line) for line in lines[1:]):
            unknown.append(block)
    (destination / "matched-stacks.perf").write_text("\n\n".join(matched) + ("\n" if matched else ""))
    (destination / "unattributed-stacks.perf").write_text("\n\n".join(unknown) + ("\n" if unknown else ""))
    count = re.search(r"\(([\d,]+) samples\)", record_log)
    lost = sum(int(m.group(1).replace(",", "")) for m in re.finditer(r"lost\s+([\d,]+)", record_log, re.I))
    summary = {"samples": len(blocks), "matched_samples": len(matched), "unattributed_samples": len(unknown),
               "multi_frame_samples": multi_frame, "application_symbol_samples": application,
               "unattributed_may_overlap_matched": True,
               "recorded_samples": int(count.group(1).replace(",", "")) if count else None, "reported_lost": lost}
    save(destination / "stack-summary.json", summary)
    if (len(blocks) < 20 or multi_frame * 2 < len(blocks) or not application or not matched
            or summary["recorded_samples"] != len(blocks) or lost):
        raise ValueError("missing, lost, mismatched or unattributable perf samples")
    return summary


def profile_command(owner, dest, name, *args, timeout=60, check=True):
    try:
        result = owner.docker(*args, timeout=timeout, check=False)
        (dest / (name + ".stdout")).write_text(result.stdout)
        (dest / (name + ".stderr")).write_text(result.stderr)
        save(dest / (name + ".json"), {"exit": result.returncode})
        if check and result.returncode:
            raise RuntimeError(f"{name} failed: exit {result.returncode}")
        return result
    except subprocess.TimeoutExpired as exc:
        def decoded(value):
            return value.decode(errors="replace") if isinstance(value, bytes) else value or ""
        (dest / (name + ".stdout")).write_text(decoded(exc.stdout))
        (dest / (name + ".stderr")).write_text(decoded(exc.stderr))
        save(dest / (name + ".json"), {"exit": None, "timeout": True})
        raise


def profile_target(owner, build, dest, suffix):
    info = profile_command(owner, dest, "target-" + suffix, "inspect", owner.db, "--format",
        '{"id":{{json .Id}},"label":{{json (index .Config.Labels "w4.owner")}},'
        '"image":{{json .Image}},"user":{{json .Config.User}},"state":{{json .State.Status}},'
        '"pid":{{.State.Pid}},"started":{{json .State.StartedAt}}}').stdout
    info = json.loads(info)
    if (("container", owner.db) not in owner.created or info["label"] != owner.token
            or info["image"] != build["image_id"] or info["state"] != "running"
            or info["user"] not in ("10001", "10001:10001")
            or not re.fullmatch(r"[0-9a-f]{64}", info["id"])):
        raise RuntimeError("profiling target is not the owned running database")
    exe = profile_command(owner, dest, "target-exe-" + suffix, "exec", info["id"], "readlink", "/proc/1/exe").stdout.strip()
    sha = profile_command(owner, dest, "target-sha-" + suffix, "exec", info["id"], "sha256sum", "/proc/1/exe").stdout.split()
    if exe != "/usr/local/bin/mors" or not sha or sha[0] != build["elf"]["sha256"]:
        raise RuntimeError("profiling PID 1 executable mismatch")
    stat = profile_command(owner, dest, "target-stat-" + suffix, "exec", info["id"], "cat", "/proc/1/stat").stdout
    fields = stat.rsplit(")", 1)
    if len(fields) != 2 or len(fields[1].split()) < 20 or not fields[1].split()[19].isdigit() or not info["pid"]:
        raise RuntimeError("cannot identify profiling process start time")
    info["process_start_ticks"] = fields[1].split()[19]
    return info


def profile_collector(owner, dest, name, target_id, phase):
    result = profile_command(owner, dest, name + "-inspect-" + phase, "inspect", name, "--format",
        '{"id":{{json .Id}},"label":{{json (index .Config.Labels "w4.owner")}},'
        '"pid_mode":{{json .HostConfig.PidMode}},"image":{{json .Image}}}', check=False)
    if result.returncode:
        if re.search(r"\bno such (?:container|object)(?::|\s*$)", result.stderr, re.I):
            return None
        raise RuntimeError("cannot inspect profiler container: " + result.stderr[-1000:])
    value = json.loads(result.stdout)
    if (value["label"] != owner.token or value["pid_mode"] != "container:" + target_id
            or value["image"] != PERF_IMAGE or not re.fullmatch(r"[0-9a-f]{64}", value["id"])):
        raise RuntimeError("profiler container ownership or target mismatch")
    return value["id"]


def profile_q6(owner, arm, mode, build, build_root, fixture, fixture_root):
    dest = owner.output / "profile" / mode
    dest.mkdir(parents=True)
    status = {"mode": mode, "status": "running", "requested_frequency_hz": 999, "event": "cpu-clock:u",
              "call_graph": "dwarf,16384", "elf_sha256": build["elf"]["sha256"], "build_id": build["build_id"]}
    save(dest / "status.json", status)
    collector = owner.prefix + "-perf"
    try:
        if owner.foreign():
            raise RuntimeError("foreign container before profile")
        owner.boot(arm, mode, True)
        owner.cgroup("profile-" + mode + "-before.txt")
        target = profile_target(owner, build, dest, "before")
        runtime_elf = dest / "mors.recording.elf"
        profile_command(owner, dest, "copy-runtime-elf", "cp", target["id"] + ":/usr/local/bin/mors", str(runtime_elf), timeout=60)
        if digest(runtime_elf) != build["elf"]["sha256"]:
            raise RuntimeError("recording ELF differs from PID 1")
        readelf = shutil.which("readelf") or shutil.which("aarch64-linux-gnu-readelf") or "readelf"
        notes = owner.command([readelf, "-n", str(runtime_elf)]).stdout
        (dest / "recording-elf-notes.txt").write_text(notes)
        if gnu_build_id(notes) != build["build_id"]:
            raise RuntimeError("recording ELF GNU build ID mismatch")
        status.update(recording_elf_sha256=digest(runtime_elf), recording_elf_build_id=build["build_id"],
                      recording_elf_path=str(runtime_elf.relative_to(owner.output)))
        source_symbols = checked_file(build_root, build["symbols"], "profile symbols")
        symbols = dest / "mors.symbols"
        shutil.copyfile(source_symbols, symbols)
        if digest(symbols) != build["symbols"]["sha256"]:
            raise RuntimeError("copied profile symbols differ from build")
        status["symbols_sha256"] = build["symbols"]["sha256"]
        status["symbols_path"] = str(symbols.relative_to(owner.output))
        def decode(name, *args, check=True):
            helper = owner.prefix + "-" + name
            owner.created.append(("container", helper))
            try:
                return profile_command(owner, dest, name, "run", "--rm", "--pull=never", "--label", owner.label,
                    "--name", helper, "--network", "none", "--user", "0:0", "-v", f"{dest}:/output:ro",
                    "-v", f"{symbols}:/symbols/usr/local/bin/mors:ro", "--entrypoint", "perf", PERF_IMAGE,
                    *args, timeout=90, check=check)
            finally:
                owner.remove("container", helper)
        version = decode("perf-version", "--version")
        if (version.stdout + version.stderr).strip() != "perf version 6.1.192":
            raise RuntimeError("unexpected profiler version")
        help_result = decode("perf-record-help", "record", "-h", check=False)
        if help_result.returncode not in (0, 129) or "--strict-freq" not in help_result.stdout + help_result.stderr:
            raise RuntimeError("profiler does not confirm --strict-freq support")
        sql = read_statement(fixture, fixture_root, "q6")
        status["sql_sha256"] = fixture["queries"]["q6"]["sql_sha256"]
        warm = owner.sql(sql, "tpch_1g", "profile-" + mode + "-warmup")
        status["warmup_sha256"] = check_result(fixture, fixture_root, "q6", warm.stdout)
        before = owner.logs()
        started = utc_now()
        owner.created.append(("container", collector))
        script = ('mkfifo /tmp/profile-control /tmp/profile-ack; exec perf record --strict-freq --delay=-1 '
                  '--control=fifo:/tmp/profile-control,/tmp/profile-ack -F 999 -e cpu-clock:u '
                  '--call-graph dwarf,16384 -p 1 -o /tmp/profile.data')
        collector_id = None
        try:
            profile_command(owner, dest, "collector-start", "run", "-d", "--pull=never", "--label", owner.label,
                "--name", collector, "--pid", "container:" + target["id"], "--network", "none", "--user", "0:0",
                "--cap-add", "PERFMON", "--cap-add", "SYS_PTRACE", "-v", f"{runtime_elf}:/usr/local/bin/mors:ro",
                "--entrypoint", "sh", PERF_IMAGE, "-ec", script, timeout=30)
            collector_id = profile_collector(owner, dest, collector, target["id"], "initial")
            if collector_id is None:
                raise RuntimeError("profiler disappeared")
            status["collector_id"] = collector_id
            save(dest / "status.json", status)
            for name, path in (("collector-elf", "/usr/local/bin/mors"), ("collector-pid1", "/proc/1/exe")):
                actual = profile_command(owner, dest, name, "exec", collector_id, "sha256sum", path).stdout.split()
                if not actual or actual[0] != build["elf"]["sha256"]:
                    raise RuntimeError("collector target ELF or PID 1 mismatch")
            profile_command(owner, dest, "collector-enable", "exec", collector_id, "sh", "-ec",
                'while [ ! -p /tmp/profile-control ] || [ ! -p /tmp/profile-ack ]; do sleep .05; done; '
                'printf "enable\\n" > /tmp/profile-control; IFS= read -r ack < /tmp/profile-ack; [ "$ack" = ack ]', timeout=15)
            sample = owner.sql(sql, "tpch_1g", "profile-" + mode + "-sample")
            status["result_sha256"] = check_result(fixture, fixture_root, "q6", sample.stdout)
            status["query_id"] = query_id(sample.stdout)
        finally:
            errors, absent = [], False
            interrupt_sent = False
            collector_exit_status = None
            try:
                rechecked = profile_collector(owner, dest, collector_id or collector, target["id"], "final")
                if rechecked is None:
                    absent = True
                    if collector_id:
                        errors.append("verified profiler confirmed absent")
                elif collector_id and collector_id != rechecked:
                    errors.append("profiler name changed ID")
                else:
                    collector_id = rechecked
            except Exception as exc:
                errors.append("profiler recheck failed: " + repr(exc))
            if collector_id and not absent:
                commands = [("collector-int", ("kill", "--signal=INT", collector_id), 15),
                            ("collector-wait", ("wait", collector_id), 20),
                            ("collector-copy", ("cp", collector_id + ":/tmp/profile.data", str(dest / "perf.data")), 30),
                            ("collector-logs", ("logs", collector_id), 20)]
                for name, command, timeout in commands:
                    try:
                        result = profile_command(owner, dest, name, *command, timeout=timeout, check=False)
                        if name == "collector-int":
                            interrupt_sent = result.returncode == 0
                        if name == "collector-wait":
                            collector_exit_status = result.stdout.strip()
                        # perf flushes the capture and can re-raise the requested SIGINT.
                        expected_exit = ("0", "130") if interrupt_sent else ("0",)
                        if result.returncode or (name == "collector-wait" and collector_exit_status not in expected_exit):
                            errors.append(name + " failed")
                    except Exception as exc:
                        errors.append(name + ": " + repr(exc))
            try:
                owner.remove("container", collector)
            except Exception as exc:
                errors.append("collector cleanup: " + repr(exc))
            save(dest / "collector-harvest.json", {"verified_id": collector_id, "confirmed_absent": absent,
                "interrupt_sent": interrupt_sent, "collector_exit_status": collector_exit_status, "errors": errors})
            if errors:
                raise RuntimeError("collector harvest failed: " + "; ".join(errors))
        after = owner.logs()
        previous = Counter(before.splitlines())
        new = []
        for line in after.splitlines():
            if previous[line]:
                previous[line] -= 1
            else:
                new.append(line)
        (dest / "service-events.log").write_text("\n".join(new) + "\n")
        route, witnesses = route_from_events("\n".join(new), status.get("query_id"), allow_batch_fallback=False)
        status.update(route=route, route_witnesses=witnesses)
        if route != mode or not witnesses:
            raise RuntimeError("profile query lacks its actual route event")
        status["foreign_events"] = owner.foreign_events(started, utc_now(), margin_seconds=3)
        status["foreign_containers"] = owner.foreign()
        if status["foreign_events"] or status["foreign_containers"]:
            raise RuntimeError("foreign container contaminated profile")
        target_after = profile_target(owner, build, dest, "after")
        if any(target_after[key] != target[key] for key in ("id", "pid", "started", "process_start_ticks")):
            raise RuntimeError("profile target changed during sampling")
        if not (dest / "perf.data").is_file() or not (dest / "perf.data").stat().st_size:
            raise RuntimeError("missing raw perf.data")
        status["perf_data_sha256"] = digest(dest / "perf.data")
        if (checked_file(build_root, build["symbols"], "profile symbols") != source_symbols
                or digest(symbols) != build["symbols"]["sha256"] or digest(runtime_elf) != build["elf"]["sha256"]):
            raise RuntimeError("symbols changed during profile")
        raw = profile_raw_perf(dest / "perf.data", dest)
        ids = decode("buildids", "buildid-list", "-i", "/output/perf.data").stdout
        target_ids = re.findall(r"(?m)^([0-9a-f]+)\s+/usr/local/bin/mors\s*$", ids)
        stacks = decode("stacks", "script", "-i", "/output/perf.data", "--symfs", "/symbols",
                        "-F", "comm,pid,tid,time,event,ip,sym,dso").stdout
        if target_ids != [build["build_id"]]:
            (dest / "unattributed-stacks.perf").write_text(stacks)
            raise RuntimeError("perf.data target GNU build ID mismatch or missing")
        log = (dest / "collector-logs.stdout").read_text() + (dest / "collector-logs.stderr").read_text()
        if re.search(r"lowering[^\n]*(?:freq|sampling rate)", log, re.I):
            raise RuntimeError("perf reported frequency reduction")
        status["samples"] = profile_stacks(stacks, log, dest)
        if status["samples"]["samples"] != raw["samples"]:
            raise RuntimeError("raw perf and decoded sample counts differ")
        status["frequency_hz"] = 999
        owner.cgroup("profile-" + mode + "-after.txt")
        status["status"] = "complete"
    except BaseException:
        status.update(status="failed", error=traceback.format_exc())
        if (dest / "perf.data").is_file():
            status["perf_data_sha256"] = digest(dest / "perf.data")
        if ("container", owner.db) in owner.created:
            try:
                (dest / "failure-service.log").write_text(owner.logs())
            except Exception as exc:
                status["failure_service_log_error"] = repr(exc)
        raise
    finally:
        save(dest / "status.json", status)
    return status


def run_profile(args, owner_type=DockerOwner, build_check=None):
    output = args.evidence.resolve()
    output.mkdir(parents=True, exist_ok=False)
    report = {"status": "queued", "arms": {}, "errors": []}
    gate = {"gate": "profile", "passed": False, "p1_passed": False, "tables": make_gate_tables([])}
    owner = None
    try:
        root = args.fixture_manifest.resolve().parent
        client = json.loads(args.client_manifest.read_text())["image_id"]
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", client):
            raise ValueError("client manifest requires immutable image_id")
        with args.lock_file.open("rb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            try:
                owner = owner_type({}, root, {}, client, output)
                owner.preflight()
                fixture = load_fixture(args.fixture_manifest)
                if "golden_normalized_sha256" not in fixture["queries"]["q6"]:
                    raise ValueError("Q6 requires frozen normalized golden SHA-256")
                owner.fixture = fixture
                def check(path):
                    def capture(command):
                        result = owner.command(command)
                        with (output / "build-preflight.jsonl").open("a") as stream:
                            stream.write(json.dumps({"argv": command, "stdout": result.stdout,
                                                     "stderr": result.stderr, "exit": result.returncode}) + "\n")
                        return result.stdout.strip()
                    return validate_build(path, run=capture, label=owner.label)
                checker = build_check or check
                left, right = checker(args.baseline_build), checker(args.candidate_build)
                validate_pair(left, right)
                owner.builds = {"A": left, "B": right}
                image = owner.text("image", "inspect", "--format", "{{.Id}} {{.Os}}/{{.Architecture}}", PERF_IMAGE).split()
                if image != [PERF_IMAGE, "linux/arm64"]:
                    raise RuntimeError("historical profiler image ID or architecture mismatch")
                save(output / "inputs.json", {"fixture_sha256": digest(args.fixture_manifest), "builds": owner.builds,
                                              "client_image": client, "profiler_image": PERF_IMAGE})
                owner.create()
                for arm, mode, build, path in (("A", "legacy", left, args.baseline_build),
                                                ("B", "vector", right, args.candidate_build)):
                    try:
                        report["arms"][mode] = profile_q6(owner, arm, mode, build, path.resolve().parent, fixture, root)
                    finally:
                        save(output / "profile.json", report)
                    owner.stop()
                if load_fixture(args.fixture_manifest) != fixture:
                    raise RuntimeError("fixture changed during profile")
                report["status"] = "complete"
                gate["passed"] = True
            finally:
                if owner is not None:
                    owner.cleanup()
    except BaseException:
        report["status"] = "failed"
        report["errors"].append(traceback.format_exc())
        gate["passed"] = False
        gate["error"] = report["errors"][-1]
    finally:
        save(output / "profile.json", report)
        save(output / "gate.json", gate)
    return 0 if gate["passed"] else 1


def run_q6_count(args, owner_type=DockerOwner, build_check=None):
    """Independent diagnostic run; it never executes the formal timing loop."""
    output = args.evidence.resolve()
    output.mkdir(parents=True, exist_ok=False)
    report = {"status": "queued", "records": [], "errors": []}
    verdict = {"gate": "p1", "passed": False, "p1_passed": False}
    owner = None
    seen_ids = set()
    metric_columns = ("strict_cold_eligible", "cold_blocks", "cold_pruned_blocks", "cold_rows", "hot_rows",
                      "selected_rows", "cold_selected_rows", "hot_selected_rows", "scan_worker_morsels",
                      "scan_worker_productive_morsels", "sum_worker_morsels",
                      "predicate_bytes", "projection_bytes", "visibility_bytes", "location_bytes",
                      "repeated_read_bytes", "physical_total_bytes", "cold_physical_bytes", "hot_physical_bytes",
                      "object_payload_bytes", "inline_payload_bytes", "cold_observed_payload_bytes", "hot_payload_bytes", "hot_candidate_bytes",
                      "hot_delivery_bytes", "statement_hot_payload_bytes", "statement_hot_delivered_rows",
                      "object_side_bytes", "directory_delivery_bytes", "object_handle_hits",
                      "object_handle_misses", "decoded_cache_requests", "decoded_cache_value_bytes",
                      "logical_projection_bytes", "cold_logical_projection_bytes", "hot_logical_projection_bytes", "decoded_bytes", "decode_cpu_ns",
                      "worker_scan_cpu_ns", "coordinator_scan_cpu_ns", "prepare_scan_cpu_ns", "projection_prepare_cpu_ns",
                      "cold_scan_cpu_ns", "hot_inclusive_cpu_ns", "hot_scan_cpu_ns", "total_scan_cpu_ns", "scan_ns_per_byte", "cycles",
                      "sum_worker_cpu_ns", "decode_percent", "cold_attempt_decode_percent", "profile_decode", "query_cpu_ns", "query_wall_ns",
                      "pure_wait_ns", "io_handoff_wall_ns")
    columns = ("round", "arm", "mode", "phase", "query_id", "sql_sha256", "statement_path", "result_sha256",
               "result_path", "result_raw_sha256", "raw_path", "raw_sha256", "route", "operators",
               "client_wall_ns", "cgroup_cpu_usage_ns", "cgroup_before", "cgroup_after", *metric_columns, "gaps")

    def persist():
        save(output / "q6-count.json", report)
        with (output / "q6-scan.tsv").open("w", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=columns, delimiter="\t", extrasaction="ignore")
            writer.writeheader()
            for item in report["records"]:
                flattened = {**item, **item.get("values", {})}
                writer.writerow({key: json.dumps(flattened[key], sort_keys=True, ensure_ascii=False)
                                 if isinstance(flattened.get(key), (dict, list)) else
                                 (flattened.get(key) if flattened.get(key) is not None else "NA") for key in columns})

    def cgroup_usage(path):
        content = path.read_text()
        section = re.search(r"(?ms)^\[cpu\.stat\]\n(.*?)(?=^\[|\Z)", content)
        match = re.search(r"(?m)^usage_usec ([0-9]+)$", section.group(1)) if section else None
        if not match:
            raise ValueError("missing cpu.stat usage_usec")
        return int(match.group(1))

    try:
        fixture_root = args.fixture_manifest.resolve().parent
        client = json.loads(args.client_manifest.read_text())["image_id"]
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", client):
            raise ValueError("client manifest requires immutable image_id")
        with args.lock_file.open("rb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            try:
                owner = owner_type({}, fixture_root, {}, client, output)
                owner.preflight()
                fixture = load_fixture(args.fixture_manifest)
                if any("golden_normalized_sha256" not in item for item in fixture["queries"].values()):
                    raise ValueError("live fixture requires normalized frozen results")
                owner.fixture = fixture

                def check_with_evidence(path):
                    def capture(command):
                        result = owner.command(command)
                        with (output / "build-preflight.jsonl").open("a") as stream:
                            stream.write(json.dumps({"argv": command, "stdout": result.stdout,
                                                     "stderr": result.stderr, "exit": result.returncode}) + "\n")
                        return result.stdout.strip()
                    return validate_build(path, run=capture, label=owner.label)

                checker = build_check or check_with_evidence
                left, right = checker(args.baseline_build), checker(args.candidate_build)
                validate_pair(left, right)
                owner.builds = {"A": left, "B": right}
                save(output / "inputs.json", {"fixture": str(args.fixture_manifest.resolve()),
                     "fixture_sha256": digest(args.fixture_manifest), "builds": owner.builds,
                     "client_image": client, "mode": "q6-count",
                     "clock_scope": "client wall includes mysql/container overhead; cgroup CPU delta includes all service threads and snapshot overhead; neither is formal timing"})
                owner.create()
                report["status"] = "running"
                runs = [(number, arm, "legacy" if arm == "A" else "auto")
                        for number, order in enumerate(ORDER, 1) for arm in order]
                runs.append(("strict", "B", "vector"))
                for number, arm, mode in runs:
                    owner.boot(arm, mode, True, scan_diagnostic=True)
                    for phase in ("warmup", "measured"):
                        name = f"q6-count-{number}-{arm}-{mode}-{phase}"
                        row = {"round": number, "arm": arm, "mode": mode, "phase": phase,
                               "sql_sha256": fixture["queries"]["q6"]["sql_sha256"], "gaps": []}
                        report["records"].append(row)
                        started = utc_now()
                        result = None
                        interrupted = None
                        try:
                            if owner.foreign():
                                raise RuntimeError("foreign container before diagnostic query")
                            sql = read_statement(fixture, fixture_root, "q6")
                            owner.cgroup(name + "-before.txt")
                            row["cgroup_before"] = name + "-before.txt"
                            query_start = time.monotonic_ns()
                            try:
                                result = owner.sql(sql, "tpch_1g", name)
                            finally:
                                row["client_wall_ns"] = time.monotonic_ns() - query_start
                                owner.cgroup(name + "-after.txt")
                                row["cgroup_after"] = name + "-after.txt"
                            row["result_sha256"] = check_result(fixture, fixture_root, "q6", result.stdout)
                        except BaseException as exc:
                            row["gaps"].append("query: " + repr(exc))
                            if not isinstance(exc, Exception):
                                interrupted = exc
                        try:
                            before_cpu = cgroup_usage(output / row["cgroup_before"])
                            after_cpu = cgroup_usage(output / row["cgroup_after"])
                            if after_cpu < before_cpu or (after_cpu - before_cpu) * 1000 >= 2**64:
                                raise ValueError("cgroup CPU counter decreased or overflowed")
                            row["cgroup_cpu_usage_ns"] = (after_cpu - before_cpu) * 1000
                        except (KeyError, OSError, ValueError) as exc:
                            row["gaps"].append("cgroup CPU: " + repr(exc))
                        raw_result = output / "raw" / name / "stdout.tsv"
                        if raw_result.is_file():
                            row["result_path"] = str(raw_result.relative_to(output))
                            row["result_raw_sha256"] = digest(raw_result)
                        statement = raw_result.with_name("statement.sql")
                        if statement.is_file():
                            row["statement_path"] = str(statement.relative_to(output))
                        else:
                            row["gaps"].append("saved SQL statement unavailable")
                        qid = query_id(result.stdout) if result else (query_id(raw_result.read_text()) if raw_result.is_file() else None)
                        row["query_id"] = qid
                        if qid in seen_ids or qid is None:
                            row["gaps"].append("query ID missing or duplicated")
                        if qid:
                            seen_ids.add(qid)
                        raw_scan = raw_result.with_name("scan-docker.log")
                        try:
                            owner.collect_scan(qid if interrupted is None else None, raw_scan)
                        except Exception as exc:
                            row["gaps"].append("scan collection: " + repr(exc))
                        for channel in ("stdout", "stderr"):
                            failed = raw_scan.with_suffix(".read-error." + channel)
                            if failed.is_file():
                                row["scan_read_error_" + channel] = str(failed.relative_to(output))
                        if raw_scan.is_file():
                            row["raw_path"] = str(raw_scan.relative_to(output))
                            row["raw_sha256"] = digest(raw_scan)
                            raw = raw_scan.read_bytes()
                            route, witnesses = route_from_events(raw.decode("utf-8", errors="replace"), qid)
                            row["route"] = route
                            row["operators"] = route_operators(raw.decode("utf-8", errors="replace"), qid)
                            expected = "legacy" if arm == "A" else "vector"
                            if route != expected or not witnesses:
                                row["gaps"].append("route missing or mismatched")
                            try:
                                reduced = q6_scan_reduce(raw, qid, expected)
                                row["values"] = reduced["values"]
                                row["gaps"].extend(reduced["gaps"])
                            except (ValueError, UnicodeError) as exc:
                                row["gaps"].append("reduction: " + repr(exc))
                        foreign = owner.foreign_events(started, utc_now(), margin_seconds=3)
                        if foreign or owner.foreign():
                            row["foreign_events"] = foreign
                            row["gaps"].append("diagnostic window contaminated")
                        persist()
                        if interrupted is not None:
                            raise interrupted
                    owner.stop()
                if load_fixture(args.fixture_manifest) != fixture:
                    raise RuntimeError("fixture changed during diagnostic run")
                auto = [r for r in report["records"] if r["mode"] == "auto" and r["phase"] == "measured"]
                strict = [r for r in report["records"] if r["mode"] == "vector" and r["phase"] == "measured"]
                if len(strict) != 1 or any(not r.get("operators") or r["operators"] != strict[0].get("operators") for r in auto):
                    verdict["strict_operator_gap"] = "auto and strict operator evidence missing or differs"
                report["status"] = "gate_failed"
                verdict["tables"] = make_gate_tables(report["records"])
            finally:
                if owner is not None:
                    owner.cleanup()
    except BaseException:
        report["status"] = "failed"
        report["errors"].append(traceback.format_exc())
        verdict["error"] = report["errors"][-1]
    finally:
        persist()
        save(output / "gate.json", verdict)
    return 1


def run_live(args, owner_type=DockerOwner, build_check=None):
    output = args.evidence.resolve()
    output.mkdir(parents=True, exist_ok=False)
    report = {"status": "queued", "records": [], "suites": [], "diagnostics": {}, "errors": []}
    verdict = {"gate": args.gate, "passed": False}
    owner = None
    drift = getattr(args, "mode", "timing") == "parent-drift"
    if drift:
        verdict.update(gate="parent-drift", requested_gate=args.gate)
    try:
        fixture_root = args.fixture_manifest.resolve().parent
        client = json.loads(args.client_manifest.read_text())["image_id"]
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", client):
            raise ValueError("client manifest requires immutable image_id")
        targets = set(QUERIES) if args.target_vector == "all" else set(args.target_vector.split(","))
        if not targets or not targets <= set(QUERIES):
            raise ValueError("invalid target-vector")
        with args.lock_file.open("rb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            try:
                # Admission comes before any container, including fingerprint probes.
                owner = owner_type({}, fixture_root, {}, client, output)
                owner.preflight()
                fixture = load_fixture(args.fixture_manifest)
                if any("golden_normalized_sha256" not in item for item in fixture["queries"].values()):
                    raise ValueError("live fixture requires frozen normalized golden SHA-256 for every query")
                owner.fixture = fixture
                def check_with_evidence(path):
                    def capture(command):
                        result = owner.command(command)
                        with (output / "build-preflight.jsonl").open("a") as stream:
                            stream.write(json.dumps({"argv": command, "stdout": result.stdout,
                                                     "stderr": result.stderr, "exit": result.returncode}) + "\n")
                        return result.stdout.strip()
                    return validate_build(path, run=capture, label=owner.label)
                checker = build_check or check_with_evidence
                left, right = checker(args.baseline_build), checker(args.candidate_build)
                if drift:
                    if left["revision"] == right["revision"]:
                        raise ValueError("parent and candidate commits must differ")
                    parent = owner.command(["git", "-C", str(Path(__file__).resolve().parents[1]), "rev-parse",
                                            right["revision"] + "^1"]).stdout.strip()
                    if left["revision"] != parent:
                        raise ValueError("baseline is not the candidate's first parent")
                else:
                    validate_pair(left, right)
                owner.builds = {"A": left, "B": right}
                save(output / "inputs.json", {"fixture": str(args.fixture_manifest.resolve()),
                     "fixture_sha256": hashlib.sha256(args.fixture_manifest.read_bytes()).hexdigest(),
                     "builds": owner.builds, "client_image": client, "targets": sorted(targets),
                     "mode": "parent-drift" if drift else "timing"})
                owner.create()
                report["status"] = "running"
                rounds = list(enumerate(ORDER, 1)) if drift else [(0, "AB"), *enumerate(ORDER, 1)]
                for round_no, order in rounds:
                    for arm in order:
                        mode = "legacy" if drift or round_no == 0 or arm == "A" else "auto"
                        owner.boot(arm, mode, False)
                        for phase in ("warmup", "measured"):
                            suite_start = time.monotonic()
                            suite_begin = utc_now()
                            if owner.foreign():
                                raise RuntimeError("foreign container before suite")
                            owner.cgroup(f"cgroup-{round_no}-{arm}-{phase}-before.txt")
                            for query in QUERIES:
                                name = f"timing-{round_no}-{arm}-{phase}-{query}"
                                record = {"round": round_no, "arm": arm, "phase": phase, "query": query,
                                          "sql_sha256": fixture["queries"][query]["sql_sha256"]}
                                try:
                                    if owner.foreign():
                                        raise RuntimeError("foreign container before query")
                                    started = utc_now()
                                    sql = read_statement(fixture, fixture_root, query)
                                    before = time.monotonic()
                                    result = owner.sql(sql, "tpch_1g", name)
                                    record.update(exit=0, seconds=time.monotonic() - before,
                                                  result=f"raw/{name}/stdout.tsv")
                                    record["result_sha256"] = check_result(fixture, fixture_root, query, result.stdout)
                                    ended = utc_now()
                                    record["foreign_events"] = owner.foreign_events(started, ended)
                                    record["contamination_checked"] = True
                                    if record["foreign_events"] or owner.foreign():
                                        raise RuntimeError("foreign container contaminated query")
                                except BaseException as exc:
                                    record["error"] = repr(exc)
                                    report["records"].append(record)
                                    save(output / "records.json", report["records"])
                                    raise
                                report["records"].append(record)
                                save(output / "records.json", report["records"])
                            suite_end = time.monotonic()
                            owner.cgroup(f"cgroup-{round_no}-{arm}-{phase}-after.txt")
                            state = owner.text("inspect", owner.db, "--format", "{{.State.Status}} OOM={{.State.OOMKilled}}")
                            if state != "running OOM=false":
                                raise RuntimeError(f"service failed during suite: {state}")
                            suite_events = owner.foreign_events(suite_begin, utc_now(), margin_seconds=3)
                            if suite_events or owner.foreign():
                                save(output / f"contamination-{round_no}-{arm}-{phase}.json", suite_events)
                                raise RuntimeError("foreign container contaminated suite")
                            report["suites"].append({"round": round_no, "arm": arm, "phase": phase,
                                                     "wall_seconds": suite_end - suite_start,
                                                     "query_seconds_sum": sum(r["seconds"] for r in report["records"]
                                                         if r["round"] == round_no and r["arm"] == arm and r["phase"] == phase)})
                            save(output / "run.json", report)
                        owner.stop()
                # Route evidence is deliberately collected outside formal timing.
                diagnostic_ids = set()
                diagnostic_suites = [("A", "legacy", QUERIES), ("B", "legacy", QUERIES)]
                if not drift:
                    diagnostic_suites += [("B", "auto", QUERIES), ("B", "vector", STRICT_QUERIES)]
                diagnostic_suites = [(arm, mode, queries, False, False) for arm, mode, queries in diagnostic_suites]
                if args.gate == "p1" and not drift:
                    diagnostic_suites = [
                        run for arm, mode, queries, _, _ in diagnostic_suites
                        for run in ((arm, mode, ("q6",), True, False),
                                    (arm, mode, tuple(q for q in queries if q == "q9"), False, True),
                                    (arm, mode, tuple(q for q in queries if q == "q15"), True, True),
                                    (arm, mode, tuple(q for q in queries if q not in ("q6", "q9", "q15")), False, False))
                    ]
                detail_records = []
                for arm, mode, queries, capture_scan, capture_detail in diagnostic_suites:
                    if not queries:
                        continue
                    owner.boot(arm, mode, True, scan_diagnostic=capture_scan, detail_diagnostic=capture_detail,
                               q15_diagnostic=queries == ("q15",) and capture_scan and capture_detail)
                    for query in queries:
                        name = f"diagnostic-{arm}-{mode}-{query}"
                        if owner.foreign():
                            raise RuntimeError("foreign container before diagnostic query")
                        started = utc_now()
                        before = "" if capture_scan else owner.logs()
                        sql = read_statement(fixture, fixture_root, query)
                        result, error, interrupted = None, None, None
                        try:
                            result = owner.sql(sql, "tpch_1g", name)
                            check_result(fixture, fixture_root, query, result.stdout)
                        except BaseException as exc:
                            error = repr(exc)
                            if not isinstance(exc, Exception):
                                interrupted = exc
                        finally:
                            after = "" if capture_scan else owner.logs()
                        raw_stdout = output / "raw" / name / "stdout.tsv"
                        qid = query_id(result.stdout) if result is not None else (
                            query_id(raw_stdout.read_text()) if raw_stdout.exists() else None)
                        scan = None
                        if capture_scan:
                            raw_scan = raw_stdout.with_name("scan-docker.log")
                            scan = {}
                            try:
                                events = owner.collect_scan(qid if interrupted is None else None, raw_scan)
                                scan.update(events=len(events), strict_cold=events[-1]["strict_cold_eligible"] == "true")
                            except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired) as exc:
                                scan["error"] = repr(exc)
                            if raw_scan.is_file():
                                scan.update(path=str(raw_scan.relative_to(output)), sha256=digest(raw_scan))
                                after = raw_scan.read_bytes().decode("utf-8", errors="replace")
                            for stream in ("stdout", "stderr"):
                                failed_read = raw_scan.with_suffix(".read-error." + stream)
                                if failed_read.is_file():
                                    scan["read_error_" + stream] = str(failed_read.relative_to(output))
                        if capture_detail:
                            raw_detail = raw_stdout.with_name("detail-docker.log")
                            detail_error = None
                            try:
                                owner.collect_detail(query, qid if interrupted is None else None, raw_detail)
                            except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired) as exc:
                                detail_error = repr(exc)
                            if raw_detail.is_file():
                                after = raw_detail.read_bytes().decode("utf-8", errors="replace")
                        previous = Counter(before.splitlines())
                        new = []
                        for line in after.splitlines():
                            if previous[line]:
                                previous[line] -= 1
                            else:
                                new.append(line)
                        path = output / "raw" / name / "service-events.log"
                        path.write_text("\n".join(new) + "\n")
                        foreign = owner.foreign_events(started, utc_now(), margin_seconds=3)
                        if foreign or owner.foreign():
                            save(output / f"contamination-{name}.json", foreign)
                            raise RuntimeError("foreign container contaminated diagnostic query")
                        route, witnesses = route_from_events("\n".join(new), qid)
                        duplicate_id = qid is not None and qid in diagnostic_ids
                        if qid is not None:
                            diagnostic_ids.add(qid)
                        expected = "vector" if mode == "vector" or (mode == "auto" and query in targets) else "legacy"
                        report["diagnostics"][f"{arm}/{mode}/{query}"] = {
                            "query_id": qid, "route": route, "expected": expected,
                            "event_path": str(path.relative_to(output)), "witnesses": witnesses,
                            "operators": route_operators("\n".join(new), qid), "error": error,
                            "duplicate_query_id": duplicate_id,
                            "confirmed": error is None and route == expected and bool(witnesses) and not duplicate_id}
                        if scan is not None:
                            report["diagnostics"][f"{arm}/{mode}/{query}"]["scan_evidence"] = scan
                        if capture_detail:
                            detail = {"query": query, "route": route, "expected_route": expected, "query_id": qid,
                                      "arm": arm, "mode": mode, "query_error": error,
                                      "duplicate_query_id": duplicate_id}
                            if raw_detail.is_file():
                                detail["raw"] = {"path": str(raw_detail.relative_to(output)), "sha256": digest(raw_detail)}
                                if query == "q15" and qid:
                                    text = raw_detail.read_text(errors="replace")
                                    identities = set(re.findall(rf'mors_cte query_id={re.escape(qid)} [^\n]*?cte_scope=(\d+) cte_ordinal=(\d+)', text))
                                    if len(identities) == 1:
                                        detail["declaration"] = ":".join(next(iter(identities)))
                            if detail_error:
                                detail["collection_error"] = detail_error
                            for stream in ("stdout", "stderr"):
                                failed_read = raw_detail.with_suffix(".read-error." + stream)
                                if failed_read.is_file():
                                    detail["read_error_" + stream] = str(failed_read.relative_to(output))
                            detail_records.append(detail)
                            report["diagnostics"][f"{arm}/{mode}/{query}"]["detail_evidence"] = detail
                        save(output / "run.json", report)
                        if interrupted is not None:
                            raise interrupted
                    owner.stop()
                if load_fixture(args.fixture_manifest) != fixture:
                    raise RuntimeError("fixture manifest changed during run")
                if args.gate == "p1" and not drift:
                    save(output / "diagnostic-records.json", detail_records)
                    detail_tables = reduce_diagnostic_records(detail_records, output)
                    save(output / "diagnostic-tables.json", detail_tables)
                    write_diagnostic_tables(output, detail_tables["tables"])
                gaps = [key for key, row in report["diagnostics"].items() if not row["confirmed"]]
                strict_gaps = []
                if not drift:
                    for query in STRICT_QUERIES:
                        auto = report["diagnostics"][f"B/auto/{query}"]
                        strict = report["diagnostics"][f"B/vector/{query}"]
                        if (not auto["confirmed"] or not strict["confirmed"] or auto["route"] != "vector"
                                or not auto["operators"] or auto["operators"] != strict["operators"]):
                            strict_gaps.append(query)
                verdict.update(timing_complete=True, coverage_passed=not gaps, route_gaps=gaps,
                               strict_operator_gaps=strict_gaps,
                               tables=make_gate_tables(report["records"]),
                               timing_scope="per-query MySQL client wall includes raw evidence overhead; "
                                            "suite wall includes per-query verification and exclusivity checks; "
                                            "not directly comparable with historical suite timings",
                               unverified=["actual worker utilization", "temporary disk peak", "build provenance attestation",
                                           "completeness of observed operator events"])
                # P1 additionally requires the yet-unadapted F1-F3 and profile gates.
                verdict["coverage_passed"] = not drift and not gaps and not strict_gaps
                verdict["passed"] = (not gaps) if drift else (args.gate == "coverage" and verdict["coverage_passed"])
                if drift:
                    comparison = {}
                    for query in QUERIES:
                        totals = {arm: sum(row["seconds"] for row in report["records"]
                                           if row["query"] == query and row["arm"] == arm and row["phase"] == "measured")
                                  for arm in "AB"}
                        comparison[query] = {"parent_seconds_sum": totals["A"], "candidate_seconds_sum": totals["B"],
                                             "candidate_over_parent": totals["B"] / totals["A"] if totals["A"] else None}
                    save(output / "drift.json", {"queries": comparison, "suites": report["suites"]})
                    verdict["drift_scope"] = "two legacy builds; timing evidence only, no performance threshold or P1 release"
                report["status"] = "completed" if verdict["passed"] else "gate_failed"
            finally:
                if owner is not None:
                    owner.cleanup()
    except BaseException:
        report["status"] = "failed"
        report["errors"].append(traceback.format_exc())
        verdict["passed"] = False
        verdict["error"] = report["errors"][-1]
    finally:
        if "route_gaps" not in verdict:
            verdict["route_gaps"] = [f"{arm}/{mode}/{query}"
                for arm, mode, queries in (("A", "legacy", QUERIES), ("B", "legacy", QUERIES),
                                            ("B", "auto", QUERIES), ("B", "vector", STRICT_QUERIES))
                for query in queries
                if not report["diagnostics"].get(f"{arm}/{mode}/{query}", {}).get("confirmed")]
        save(output / "run.json", report)
        save(output / "gate.json", verdict)
    return 0 if verdict["passed"] else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture-manifest", type=Path, required=True)
    parser.add_argument("--records", type=Path, help="offline normalized evidence; omit for live run")
    parser.add_argument("--reduce-records", type=Path, help="offline Q6/Q9/Q15 raw diagnostic record manifest")
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--baseline-build", type=Path)
    parser.add_argument("--candidate-build", type=Path)
    parser.add_argument("--lock-file", type=Path)
    parser.add_argument("--client-manifest", type=Path)
    parser.add_argument("--mode", choices=("timing", "parent-drift", "profile", "q6-count"), default="timing",
                        help="parent-drift uses baseline-build as clean ancestor; both routes are legacy")
    parser.add_argument("--baseline-route", choices=("legacy",), default="legacy")
    parser.add_argument("--candidate-route", choices=("auto",), default="auto")
    parser.add_argument("--order", choices=("AB,BA,AB",), default="AB,BA,AB")
    parser.add_argument("--workers", type=int, choices=(2,), default=2)
    parser.add_argument("--required-matches", type=int, choices=(22,), default=22)
    parser.add_argument("--target-vector", default="q6,q9,q15")
    parser.add_argument("--gate", choices=("p1", "coverage", "profile"), required=True)
    args = parser.parse_args()
    if args.reduce_records is not None:
        if args.records is not None or args.mode != "timing" or args.gate != "p1":
            parser.error("--reduce-records requires --gate p1 and no other mode or records")
        args.evidence.mkdir(parents=True, exist_ok=False)
        try:
            records = json.loads(args.reduce_records.read_text())
            verdict = reduce_diagnostic_records(records, args.reduce_records.parent)
            verdict.update(gate="p1", passed=False, source_manifest=str(args.reduce_records.resolve()),
                           source_manifest_sha256=digest(args.reduce_records))
            write_diagnostic_tables(args.evidence, verdict["tables"])
        except Exception:
            verdict = {"gate": "p1", "passed": False, "status": "failed", "error": traceback.format_exc()}
        save(args.evidence / "gate.json", verdict)
        print(json.dumps(verdict, ensure_ascii=False, indent=2))
        return 1
    if (args.mode == "profile") != (args.gate == "profile"):
        parser.error("--mode profile and --gate profile must be used together")
    if args.mode == "q6-count" and args.gate != "p1":
        parser.error("--mode q6-count requires --gate p1")
    if args.records is None:
        if not all((args.baseline_build, args.candidate_build, args.lock_file, args.client_manifest)):
            parser.error("live mode requires both build manifests, client manifest and shared lock")
        if args.mode == "q6-count":
            return run_q6_count(args)
        return run_profile(args) if args.mode == "profile" else run_live(args)
    if args.mode in ("parent-drift", "profile", "q6-count"):
        parser.error("parent-drift, profile and q6-count require a live run")
    args.evidence.mkdir(parents=True, exist_ok=False)
    verdict = {"gate": args.gate, "passed": False}
    try:
        fixture = load_fixture(args.fixture_manifest)
        build_args = (args.baseline_build, args.candidate_build, args.lock_file)
        if any(build_args) and not all(build_args):
            raise ValueError("both build manifests and the shared lock are required together")
        if all(build_args):
            with args.lock_file.open("rb") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                left = validate_build(args.baseline_build)
                right = validate_build(args.candidate_build)
                validate_pair(left, right)
            verdict["build_preflight"] = {"baseline_image": left["image_id"],
                                           "candidate_image": right["image_id"],
                                           "elf_sha256": left["elf"]["sha256"],
                                           "revision": left["revision"]}
        targets = set(args.target_vector.split(",")) if args.target_vector != "all" else set(QUERIES)
        if not targets or not targets <= set(QUERIES):
            raise ValueError("invalid target-vector")
        records = json.loads(args.records.read_text())
        if not isinstance(records, list):
            raise ValueError("records must be a JSON array")
        verdict["normalized_records"] = verify_rounds(records, fixture, args.fixture_manifest.parent,
                                                       args.records.parent, targets)
        verdict["tables"] = make_gate_tables(records)
        # Offline records do not prove runtime identity, exclusivity or actual
        # event provenance. They can diagnose evidence, never release a gate.
        verdict["missing_runtime_proof"] = ["running SQL service image/ELF and build identity", "exclusive window and contamination checks",
                                            "actual route event adapter", "A/A and independent parent drift"]
    except Exception:
        verdict["error"] = traceback.format_exc()
    save(args.evidence / "gate.json", verdict)
    print(json.dumps(verdict, ensure_ascii=False, indent=2))
    return 1


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: (_ for _ in ()).throw(KeyboardInterrupt("SIGTERM")))
    raise SystemExit(main())
