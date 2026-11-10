#!/usr/bin/env python3
"""Run the built service with an independent mysql CLI and synthetic data only."""
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]


def sample(pid):
    rss, cpu = subprocess.check_output(
        ["ps", "-p", str(pid), "-o", "rss=,time="], text=True
    ).split()
    fields = [float(value) for value in cpu.split(":")]
    seconds = sum(value * 60 ** i for i, value in enumerate(reversed(fields)))
    return {"rss_kib": int(rss), "cpu_seconds": seconds}


def main():
    client = shutil.which("mysql")
    if client is None:
        raise SystemExit("mysql CLI is required for this optional smoke experiment")
    binary = ROOT / "bin/mors"
    with tempfile.TemporaryDirectory(prefix="mors-service-") as path:
        env = dict(os.environ, MORS_PASSWORD="synthetic-smoke-only", MYSQL_PWD="synthetic-smoke-only")
        process = subprocess.Popen(
            [str(binary), "serve", "--data", path, "--listen", "127.0.0.1:0", "--user", "fixture"],
            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
        )
        try:
            ready = process.stderr.readline()
            port = re.search(r"listening on 127\.0\.0\.1:(\d+)", ready)
            if port is None:
                raise RuntimeError("service did not report a loopback listener: " + ready)
            before = sample(process.pid)
            started = time.monotonic()
            time.sleep(3)
            after = sample(process.pid)
            elapsed = time.monotonic() - started
            sql = """CREATE TABLE t(id BIGINT PRIMARY KEY, embedding VECF32(2));
INSERT INTO t VALUES(1,'[0,0]'),(2,'[3,4]');
BEGIN;
UPDATE t SET embedding='[6,8]' WHERE id=1;
ROLLBACK;
SELECT id,l2_distance(embedding,'[0,0]') AS distance FROM t ORDER BY distance;
"""
            output = subprocess.check_output(
                [client, "--no-defaults", "--ssl-mode=DISABLED", "--protocol=TCP", "-h", "127.0.0.1",
                 "-P", port.group(1), "-u", "fixture", "-N", "-B", "default"],
                input=sql, env=env, text=True, timeout=10,
            )
            if output != "1\t0\n2\t5\n":
                raise RuntimeError("unexpected SQL result: " + repr(output))
            report = {
                "platform": platform.platform(),
                "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
                "client_version": subprocess.check_output([client, "--version"], text=True).strip(),
                "version": json.loads(subprocess.check_output([str(binary), "version"], text=True)),
                "idle_before": before, "idle_after": after,
                "idle_sample_seconds": elapsed,
                "idle_cpu_percent_one_core": 100 * (after["cpu_seconds"] - before["cpu_seconds"]) / elapsed,
                "mysql_result": output,
                "limitations": "3-second empty-service idle sample; not MO parity, throughput, peak memory or performance comparison",
            }
            target = ROOT / "target/service-smoke.json"
            target.parent.mkdir(exist_ok=True)
            target.write_text(json.dumps(report, indent=2) + "\n")
            print(json.dumps(report, indent=2))
        finally:
            process.terminate()
            try:
                process.wait(timeout=8)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise RuntimeError("service failed graceful shutdown")


if __name__ == "__main__":
    main()
