import hashlib
import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import time
import unittest
import uuid
from types import SimpleNamespace
import subprocess
import struct
from unittest.mock import patch
import zlib

from w4_evidence import QUERIES, TABLES, load_fixture, make_gate_tables, q6_scan_reduce, reduce_diagnostic_records, result_bytes, scan_events
from w4_sf1 import (ORDER, PERF_IMAGE, DockerOwner, main, profile_q6, profile_raw_perf, profile_stacks, route_from_events, run_live, run_pair, run_profile, run_q6_count,
                    validate_build, validate_pair, verify_rounds)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def scan_line(qid, fields):
    raw = f"mors_scan query_id={qid} {fields}".encode()
    return raw + f" crc32={zlib.crc32(raw):08x}\n".encode()


def perf_fixture(freq=999, freq_mode=True, pid=1, event_id=42, lost=0, mapping=True, throttle=False, exclude_user=False):
    sample_type = 0x4f  # IP, TID, TIME, ADDR, ID
    attr = bytearray(144)
    struct.pack_into("<IIQQQQQ", attr, 0, 1, 128, 0, freq, sample_type, 0,
                     0x60 | (0x400 if freq_mode else 0) | (0x10 if exclude_user else 0))
    struct.pack_into("<QQ", attr, 128, 104, 8)
    def record(typ, data):
        return struct.pack("<IHH", typ, 0, len(data) + 8) + data
    records = b""
    if mapping:
        mmap = struct.pack("<IIQQQIIQQII", 1, 1, 0x400000, 0x1000, 0, 0, 0, 0, 0, 5, 2)
        records += record(10, mmap + b"/usr/local/bin/mors\0")
    for _ in range(20):
        records += record(9, struct.pack("<QIIQQQ", 0x400001, pid, 7, 100, 0, event_id))
    if lost:
        records += record(2, struct.pack("<QQ", 42, lost))
    if throttle:
        records += record(5, struct.pack("<QQQ", 100, 42, 42))
    data_off = 104 + 8 + len(attr)
    header = bytearray(104)
    header[:8] = b"PERFILE2"
    struct.pack_into("<6Q", header, 8, 104, len(attr), 112, len(attr), data_off, len(records))
    return bytes(header) + struct.pack("<Q", 42) + bytes(attr) + records


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.fixture = {"seed": {}, "ddl": self.file("ddl.sql", b"create table t (x int);"), "queries": {}}
        for name in TABLES:
            self.fixture["seed"][name] = self.file(name, b"synthetic\n")
        for name in QUERIES:
            sql = self.file(name + ".sql", b"select x from t;\n")
            golden = self.file(name + ".tsv", b"x\n")
            self.fixture["queries"][name] = {"sql": sql["path"], "sql_sha256": sql["sha256"],
                                             "golden": golden["path"], "golden_sha256": golden["sha256"],
                                             "golden_normalized_sha256": sha(b"x\n"),
                                             "order": "ordered"}
        self.manifest = self.root / "fixture.json"
        self.manifest.write_text(json.dumps(self.fixture))
        self.out = self.root / "out"
        self.out.mkdir()
        (self.out / "empty.tsv").write_bytes(b"x\nlast_query_id()\nabc\n")

    def file(self, name, content):
        (self.root / name).write_bytes(content)
        return {"path": name, "sha256": sha(content)}

    def records(self):
        rows = []
        for number, order in [(0, "AB"), *enumerate(ORDER, 1)]:
            for arm in order:
                for phase in ("warmup", "measured"):
                    for query in QUERIES:
                        rows.append({"round": number, "arm": arm, "phase": phase, "query": query,
                                     "exit": 0, "result": "empty.tsv", "result_sha256": sha(b"x\n"),
                                     "sql_sha256": self.fixture["queries"][query]["sql_sha256"],
                                     "seconds": 0.1, "route": "vector" if number and arm == "B" and query == "q6" else "legacy",
                                     "route_event": "raw event", "contamination_checked": True, "foreign_events": []})
        return rows

    def verify(self, rows):
        return verify_rounds(rows, self.fixture, self.root, self.out, {"q6"})

    def test_fixture_requires_all_inputs_and_zero_row_is_valid(self):
        self.assertEqual(load_fixture(self.manifest), self.fixture)
        self.assertTrue(self.verify(self.records())["passed"])
        self.fixture["queries"].pop("q6")
        self.manifest.write_text(json.dumps(self.fixture))
        with self.assertRaisesRegex(ValueError, "exactly"):
            load_fixture(self.manifest)

    def test_multiset_preserves_duplicates_and_ordered_checks_order(self):
        a = b"x\nb\na\na\n"
        b = b"x\na\nb\na\n"
        self.assertEqual(result_bytes(a, "multiset"), result_bytes(b, "multiset"))
        self.assertNotEqual(result_bytes(a, "ordered"), result_bytes(b, "ordered"))
        self.assertNotEqual(result_bytes(a, "multiset"), result_bytes(b"x\na\nb\n", "multiset"))
        with self.assertRaises(ValueError):
            result_bytes(b"", "ordered")

    def test_missing_sha_query_route_and_pollution_fail(self):
        for field, value in (("result_sha256", None), ("sql_sha256", None), ("route_event", None),
                             ("foreign_events", ["foreign container"])):
            rows = self.records()
            rows[0][field] = value
            self.assertFalse(self.verify(rows)["passed"], field)
        rows = self.records()
        rows.pop()
        self.assertFalse(self.verify(rows)["passed"])

    def test_reverse_order_and_unadapted_events_fail(self):
        rows = self.records()
        self.assertFalse(self.verify(list(reversed(rows)))["passed"])
        self.assertEqual(make_gate_tables([])["status"], "failed")

    def test_diagnostic_adapter_replays_source_and_rejects_changed_bytes(self):
        original = Path(__file__).with_name('fixtures') / 'w4_cte_consumers.txt'
        raw = b''.join(b'2026-12-03T22:19:00.123456789Z ' + line
                       for line in original.read_bytes().splitlines(keepends=True))
        spec = self.file('cte.log', raw)
        row = {'query': 'q15', 'route': 'vector', 'query_id': '84495a46-1b03-42b7-9933-0442c95fa6dc',
               'declaration': '0:0', 'raw': spec}
        report = reduce_diagnostic_records([row], self.root)
        self.assertEqual(report['tables']['q15'][0]['status'], 'observed')
        self.assertEqual(len(report['tables']['q15'][0]['observation']['cursor_closes']), 2)
        self.assertEqual(report['status'], 'failed')
        (self.root / 'cte.log').write_bytes(raw + b'changed')
        self.assertEqual(reduce_diagnostic_records([row], self.root)['tables']['q15'][0]['status'], 'rejected')

    def test_diagnostic_cli_writes_tables_without_passing_p1(self):
        raw = (Path(__file__).with_name('fixtures') / 'w4_cte_consumers.txt').read_bytes()
        spec = self.file('cte.log', raw)
        records = self.root / 'diagnostics.json'
        records.write_text(json.dumps([{'query': 'q15', 'route': 'vector',
            'query_id': '84495a46-1b03-42b7-9933-0442c95fa6dc', 'declaration': '0:0', 'raw': spec}]))
        dest = self.root / 'reduced'
        argv = ['w4_sf1.py', '--fixture-manifest', str(self.manifest), '--reduce-records', str(records),
                '--evidence', str(dest), '--gate', 'p1']
        with patch.object(sys, 'argv', argv), contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(main(), 1)
        verdict = json.loads((dest / 'gate.json').read_text())
        self.assertFalse(verdict['passed'])
        self.assertIn('observed', (dest / 'q15-cte.tsv').read_text())
        self.assertTrue((dest / 'q6-scan.tsv').is_file())
        self.assertTrue((dest / 'q9-joins.tsv').is_file())

    def test_scan_events_require_checked_sequence_and_terminal(self):
        stamp = b"2026-12-03T22:19:00.123456789Z "
        detail = scan_line("id", "scan=1 role=storage event_seq=1")
        summary = scan_line("id", "role=statement event_seq=2 strict_cold_candidate=false")
        terminal = scan_line("id", "role=terminal event_seq=3 evidence_status=complete dropped=0 strict_cold_eligible=false")
        complete = detail + stamp + summary + terminal
        other = scan_line("id-other", "role=terminal event_seq=1")
        self.assertEqual(len(scan_events(other + complete, "id")), 3)
        cases = (
            (complete[:-1], "CRC"),
            (complete.replace(b"role=storage", b"role=unknown"), "CRC"),
            (summary + terminal, "sequence"),
            (detail + detail + summary + terminal, "sequence"),
            (detail + summary, "terminal"),
            (detail + summary + scan_line("id", "role=terminal event_seq=3 evidence_status=lost dropped=1"), "dropped"),
            (detail + summary + scan_line("id", "role=terminal event_seq=3 evidence_status=complete dropped=0 strict_cold_eligible=true"), "qualification"),
        )
        for data, problem in cases:
            with self.subTest(problem=problem, data=data), self.assertRaisesRegex(ValueError, problem):
                scan_events(data, "id")

    def test_q6_scan_reduction_uses_owner_boundaries(self):
        def stream(details, *, cold="true", status="ok", retries="0",
                   hot_counters="hot_payload_bytes=0 hot_delivered_rows=0"):
            kind = "1" if any("route=legacy" in row for row in details) else "2"
            fields = details + [f"role=statement route_kind={kind} routes=1 completed=1 failed_or_retried={retries} sql_status={status} strict_cold_candidate={cold} {hot_counters}".rstrip(),
                                f"role=terminal evidence_status=complete dropped=0 strict_cold_eligible={cold}"]
            return b"".join(scan_line("id", f"{row} event_seq={index}") for index, row in enumerate(fields, 1))

        fields = ("blocks=1 pruned=0 visible_rows=10 selected_rows=2 predicate_bytes=4 projection_bytes=3 "
                  "visibility_bytes=1 location_bytes=2 logical_projection_bytes=8 delivered_batches=1 decode_cpu_ns=5 decoded_bytes=20 "
                  "object_payload_read_bytes=30 inline_payload_read_bytes=10 object_side_bytes=6 "
                  "directory_delivery_bytes=7 object_handle_hits=1 object_handle_misses=0 status=ok")
        cold = [f"scan=1 attempt=1 route=legacy worker={w} block={w} scan_cpu_ns=10 {fields}" for w in (0, 1)]
        cold += ["scan=1 attempt=1 route=legacy role=coordinator scan_cpu_ns=7",
                 "scan=1 attempt=1 route=legacy role=attempt workers=2 status=ok"]
        legacy = q6_scan_reduce(stream(cold), "id", "legacy")
        self.assertEqual(legacy["values"]["worker_scan_cpu_ns"], 20)
        self.assertEqual(legacy["values"]["coordinator_scan_cpu_ns"], 7)
        self.assertEqual(legacy["values"]["cold_scan_cpu_ns"], 27)
        self.assertAlmostEqual(legacy["values"]["cold_attempt_decode_percent"], 1000 / 27)
        self.assertEqual(legacy["values"]["object_payload_bytes"], 60)
        self.assertEqual(legacy["values"]["cold_observed_payload_bytes"], 80)
        self.assertEqual(legacy["values"]["scan_worker_morsels"], {"0": 1, "1": 1})
        self.assertEqual(legacy["values"]["scan_worker_productive_morsels"], {"0": 1, "1": 1})
        no_delivery = q6_scan_reduce(stream([cold[0].replace('delivered_batches=1', 'delivered_batches=0'), *cold[1:]]), "id", "legacy")
        self.assertEqual(no_delivery["values"]["scan_worker_productive_morsels"], {"1": 1})
        pruned = q6_scan_reduce(stream([cold[0].replace("pruned=0", "pruned=1"), *cold[1:]]), "id", "legacy")
        self.assertNotIn("0", pruned["values"]["scan_worker_productive_morsels"])
        rejected_block = cold[0].replace("selected_rows=2", "selected_rows=0").replace(
            "logical_projection_bytes=8", "logical_projection_bytes=0")
        rejected = q6_scan_reduce(stream([rejected_block, *cold[1:]]), "id", "legacy")
        self.assertEqual(rejected["values"]["scan_worker_morsels"], {"0": 1, "1": 1})
        self.assertEqual(rejected["values"]["scan_worker_productive_morsels"], {"1": 1})
        self.assertIn("scan_worker_productive_morsels: fewer than two productive scan workers", rejected["gaps"])
        no_projection = q6_scan_reduce(stream([cold[0].replace("logical_projection_bytes=8", "logical_projection_bytes=0"),
                                               *cold[1:]]), "id", "legacy")
        self.assertEqual(no_projection["values"]["scan_worker_productive_morsels"], {"1": 1})
        self.assertTrue(any("repeated_read" in gap for gap in legacy["gaps"]))
        hot = ("scan=2 route=legacy role=hot hot_rows=1 selected_rows=0 hot_bytes=14 "
               "candidate_bytes=7 delivery_bytes=7 logical_projection_bytes=0 hot_inclusive_cpu_ns=123 status=ok")
        hot_legacy = q6_scan_reduce(stream([*cold, hot], cold="false",
                                           hot_counters="hot_payload_bytes=14 hot_delivered_rows=1"), "id", "legacy")
        self.assertEqual(hot_legacy["values"]["hot_inclusive_cpu_ns"], 123)
        self.assertEqual(hot_legacy["values"]["statement_hot_delivered_rows"], 1)
        self.assertIsNone(hot_legacy["values"].get("hot_scan_cpu_ns"))
        self.assertEqual(hot_legacy["values"]["cold_scan_cpu_ns"], 27)
        storage = ("scan=2 route=vector role=storage cold_blocks=2 cold_rows=20 hot_rows=0 "
                   "predicate_bytes=8 projection_bytes=6 visibility_bytes=2 location_bytes=4 "
                   "logical_projection_bytes=16 decode_cpu_ns=10 decoded_bytes=40 "
                   "decoded_cache_requests=1 decoded_cache_value_bytes=5")
        coord = ("scan=2 route=vector role=coordinator selected_rows=4 scan_cpu_ns=27 io_handoff_wall_ns=9 "
                 "object_payload_read_bytes=60 inline_payload_read_bytes=20 hot_payload_read_bytes=0 "
                 "object_side_bytes=12 directory_delivery_bytes=14 object_handle_hits=2 object_handle_misses=0 status=ok")
        workers = [f"scan=2 route=vector role=sum_worker worker=ThreadId({w}) morsels=1 cpu_ns=11 status=ok" for w in (1, 2)]
        vector = q6_scan_reduce(stream([storage, *workers, coord]), "id", "vector")
        self.assertEqual(vector["values"]["cold_scan_cpu_ns"], 27)
        self.assertEqual(vector["values"]["sum_worker_cpu_ns"], 22)
        self.assertEqual(vector["values"]["sum_worker_morsels"], {"ThreadId(1)": 1, "ThreadId(2)": 1})
        self.assertIsNone(vector["values"].get("scan_worker_productive_morsels"))
        self.assertIn("scan_worker_productive_morsels: fewer than two productive scan workers", vector["gaps"])
        self.assertEqual(vector["values"]["object_payload_bytes"], 60)
        self.assertEqual(vector["values"]["decoded_cache_value_bytes"], 5)
        self.assertEqual(vector["values"]["strict_cold_eligible"], "true")
        for hot_counters in ("", "hot_payload_bytes=4 hot_delivered_rows=0",
                             "hot_payload_bytes=0 hot_delivered_rows=1"):
            invalid = q6_scan_reduce(stream([storage, *workers, coord], hot_counters=hot_counters), "id", "vector")
            self.assertEqual(invalid["values"]["strict_cold_eligible"], "false")
        contradictory = q6_scan_reduce(stream([*cold, hot]), "id", "legacy")
        self.assertEqual(contradictory["values"]["strict_cold_eligible"], "false")
        mixed = q6_scan_reduce(stream([storage.replace("hot_rows=0", "hot_rows=2"), *workers,
                                       coord.replace("scan_cpu_ns=27", "scan_cpu_ns=NA")], cold="false"), "id", "vector")
        self.assertIsNone(mixed["values"]["cold_scan_cpu_ns"])
        self.assertTrue(any("cold_scan_cpu_ns" in gap for gap in mixed["gaps"]))
        missing = q6_scan_reduce(stream([storage.replace(" decoded_bytes=40", ""), *workers, coord]), "id", "vector")
        self.assertIsNone(missing["values"]["decoded_bytes"])
        self.assertTrue(any("decoded_bytes" in gap for gap in missing["gaps"]))
        retry = q6_scan_reduce(stream(cold + ["scan=1 attempt=2 route=legacy role=attempt workers=2 status=retry"], retries="1"), "id", "legacy")
        self.assertIsNone(retry["values"]["worker_scan_cpu_ns"])
        self.assertTrue(any("retried" in gap for gap in retry["gaps"]))
        overflow = q6_scan_reduce(stream([s.replace("scan_cpu_ns=10", "scan_cpu_ns=9223372036854775808") for s in cold]), "id", "legacy")
        self.assertIsNone(overflow["values"]["worker_scan_cpu_ns"])
        self.assertTrue(any("overflow" in gap for gap in overflow["gaps"]))
        empty = q6_scan_reduce(stream([]), "id", "vector")
        self.assertIsNone(empty["values"]["cold_rows"])
        with self.assertRaisesRegex(ValueError, "did not succeed"):
            q6_scan_reduce(stream([], status="error"), "id", "vector")
        with self.assertRaises(ValueError):
            q6_scan_reduce(stream([storage])[:-1], "id", "vector")
        with self.assertRaises(ValueError):
            q6_scan_reduce(stream([storage]).replace(b"dropped=0", b"dropped=1"), "id", "vector")

    def test_scan_capture_waits_and_retains_raw_service_bytes(self):
        owner = DockerOwner({}, self.root, {}, "client", self.out)
        summary = scan_line("id", "role=statement event_seq=1 strict_cold_candidate=false")
        terminal = scan_line("id", "role=terminal event_seq=2 evidence_status=complete dropped=0 strict_cold_eligible=false")
        file = self.out / "scan-docker.log"
        with patch.object(owner, "docker", side_effect=[
            SimpleNamespace(returncode=0, stdout=b"", stderr=summary),
            SimpleNamespace(returncode=0, stdout=b"", stderr=summary + terminal),
        ]) as docker, patch("w4_sf1.time.sleep"):
            self.assertEqual(len(owner.collect_scan("id", file)), 2)
            self.assertEqual(file.read_bytes(), summary + terminal)
            self.assertTrue(all(call.kwargs["binary"] for call in docker.call_args_list))
        with patch.object(owner, "docker", return_value=SimpleNamespace(returncode=0, stdout=b"", stderr=summary)), \
                patch("w4_sf1.time.monotonic", side_effect=[0, 1, 10]):
            with self.assertRaisesRegex(ValueError, "terminal"):
                owner.collect_scan("id", file)
            self.assertEqual(file.read_bytes(), summary)

    def test_scan_capture_preserves_outputs_on_failed_log_read(self):
        owner = DockerOwner({}, self.root, {}, "client", self.out)
        summary = scan_line("id", "role=statement event_seq=1 strict_cold_candidate=false")
        prior = SimpleNamespace(returncode=0, stdout=b"", stderr=summary)
        failed = SimpleNamespace(returncode=13, stdout=b"some output\n", stderr=b"failure\n")
        timeout = subprocess.TimeoutExpired(["docker", "logs"], 10, output=b"partial stdout", stderr=b"partial stderr")
        for failure, problem in ((failed, RuntimeError), (timeout, subprocess.TimeoutExpired)):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory(dir=self.out) as directory:
                file = Path(directory) / "scan-docker.log"
                with patch.object(owner, "docker", side_effect=[prior, failure]), patch("w4_sf1.time.sleep"):
                    with self.assertRaises(problem):
                        owner.collect_scan("id", file)
                self.assertEqual(file.read_bytes(), summary)
                self.assertEqual(file.with_suffix(".read-error.stdout").read_bytes(), failure.stdout)
                self.assertEqual(file.with_suffix(".read-error.stderr").read_bytes(), failure.stderr)

        file = self.out / "missing-id.log"
        with patch.object(owner, "docker", return_value=prior):
            with self.assertRaisesRegex(ValueError, "query ID"):
                owner.collect_scan(None, file)
        self.assertEqual(file.read_bytes(), summary)

    def test_fixture_hash_mismatch(self):
        (self.root / "q6.sql").write_text("wrong")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            load_fixture(self.manifest)

    def test_profile_stacks_preserves_unknown_and_rejects_wrong_pid(self):
        matched = "mors 1/7 12.123456: cpu-clock:u: \n  123 mors_kernel::scan (/usr/local/bin/mors)\n  124 main.main (/usr/local/bin/mors)"
        unknown = "mors 1/8 12.123457: cpu-clock:u: \n  456 [unknown] (/usr/local/bin/mors)\n  457 [unknown] (/usr/local/bin/mors)"
        summary = profile_stacks("\n\n".join([matched] * 10 + [unknown] * 10), "(20 samples)", self.out)
        self.assertEqual((summary["matched_samples"], summary["unattributed_samples"]), (10, 10))
        self.assertIn("[unknown]", (self.out / "unattributed-stacks.perf").read_text())
        partial = matched + "\n  456 [unknown] (/usr/local/bin/mors)"
        summary = profile_stacks("\n\n".join([partial] * 20), "(20 samples)", self.out)
        self.assertEqual((summary["matched_samples"], summary["unattributed_samples"]), (20, 20))
        self.assertIn("[unknown]", (self.out / "unattributed-stacks.perf").read_text())
        with self.assertRaisesRegex(ValueError, "PID mismatch"):
            profile_stacks(matched.replace("1/7", "2/7"), "(1 samples)", self.out)
        self.assertIn("2/7", (self.out / "unattributed-stacks.perf").read_text())
        with self.assertRaisesRegex(ValueError, "mismatched"):
            profile_stacks("\n\n".join([matched] * 20), "(21 samples)", self.out)
        with self.assertRaisesRegex(ValueError, "lost"):
            profile_stacks("\n\n".join([matched] * 20), "(20 samples) lost 1", self.out)

    def test_profile_raw_checks_frequency_pid_mapping_and_lost(self):
        file = self.root / "perf.data"
        file.write_bytes(perf_fixture())
        result = profile_raw_perf(file, self.out)
        self.assertEqual(result["samples"], 20)
        self.assertEqual(result["attributes"][0]["sample_freq"], 999)
        self.assertTrue(result["target_ip_samples"])
        for case, raw in (("lower frequency", perf_fixture(freq=100)),
                          ("period mode", perf_fixture(freq_mode=False)),
                          ("user excluded", perf_fixture(exclude_user=True)),
                          ("wrong PID", perf_fixture(pid=2)),
                          ("wrong event", perf_fixture(event_id=43)),
                          ("missing map", perf_fixture(mapping=False)),
                          ("lost", perf_fixture(lost=2)),
                          ("throttled", perf_fixture(throttle=True)),
                          ("truncated", perf_fixture()[:-1])):
            with self.subTest(case=case):
                file.write_bytes(raw)
                with self.assertRaises(ValueError):
                    profile_raw_perf(file, self.out)
                self.assertTrue((self.out / "perf-raw-validation.json").exists())
                saved = json.loads((self.out / "perf-raw-validation.json").read_text())
                if case == "lost":
                    self.assertEqual(saved["lost_records"][0]["lost"], 2)
                    self.assertTrue(saved["lost_records"][0]["raw_hex"])
                if case == "throttled":
                    self.assertEqual(saved["throttle_records"][0]["type"], 5)

    def test_profile_real_argv_identity_failure_artifacts_and_cleanup(self):
        image = "sha256:" + "a" * 64
        elf_sha = sha(b"runtime ELF")
        symbols = self.file("profile-symbols", b"same version symbols")
        build = {"image_id": image, "elf": {"sha256": elf_sha}, "build_id": "abc123", "symbols": symbols}
        target_id, collector_id = "c" * 64, "d" * 64
        matched = "mors 1/7 12.123456: cpu-clock:u: \n  123 mors_kernel::scan (/usr/local/bin/mors)\n  124 main.main (/usr/local/bin/mors)"
        unknown = "mors 1/8 12.123457: cpu-clock:u: \n  456 [unknown] (/usr/local/bin/mors)\n  457 [unknown] (/usr/local/bin/mors)"
        sample = "\n\n".join([matched] * 10 + [unknown] * 10) + "\n"
        for failure in (None, "vector-success", "sigint-success", "unexpected-exit", "sigint-failure",
                        "target-label", "target-exe", "pid-changed", "collector-label",
                        "collector-pid", "reinspect-error", "reinspect-absent", "build-id", "low-freq", "lowering-log",
                        "missing-data", "sql-failure", "cancel", "timeout", "wrong-pid", "symbols", "collector-elf",
                        "version-mismatch", "no-strict-option"):
            with self.subTest(failure=failure):
                dest = self.root / (failure or "profile-success")
                dest.mkdir()
                calls, logs, target_checks, collector_checks = [], [], [], []
                mode = "vector" if failure == "vector-success" else "legacy"
                owner = None
                def invoke(args, **kwargs):
                    calls.append(args)
                    out, err, rc = "", "", 0
                    if args[:2] == ["docker", "inspect"]:
                        name = args[2]
                        if '"pid_mode"' in args[-1]:
                            collector_checks.append(True)
                            if len(collector_checks) > 1 and failure in ("reinspect-error", "reinspect-absent"):
                                msg = "Cannot connect: No such file or directory" if failure == "reinspect-error" else "No such container"
                                return subprocess.CompletedProcess(args, 1, "", msg)
                            out = json.dumps({"id": collector_id, "label": "foreign" if failure == "collector-label" else owner.token,
                                              "pid_mode": "container:" + ("e" * 64 if failure == "collector-pid" else target_id),
                                              "image": PERF_IMAGE})
                        elif '"state"' in args[-1]:
                            target_checks.append(True)
                            out = json.dumps({"id": target_id, "label": "foreign" if failure == "target-label" else owner.token,
                                              "image": image, "user": "10001:10001", "state": "running",
                                              "pid": 43 if failure == "pid-changed" and len(target_checks) > 1 else 42,
                                              "started": "2026-12-04T00:00:00Z"})
                        elif name.endswith("-buildids") or name.endswith("-stacks"):
                            return subprocess.CompletedProcess(args, 1, "", "No such container")
                        elif name.endswith("-perf") and failure == "reinspect-absent":
                            return subprocess.CompletedProcess(args, 1, "", "No such container")
                        else:
                            out = "foreign" if failure == "collector-label" and name.endswith("-perf") else owner.token
                    elif args[:3] == ["docker", "exec", target_id]:
                        if "readlink" in args:
                            out = "/other\n" if failure == "target-exe" else "/usr/local/bin/mors\n"
                        elif "cat" in args:
                            out = "1 (mors) " + " ".join(["S"] + ["1"] * 19) + "\n"
                        else:
                            out = elf_sha + " /proc/1/exe\n"
                    elif args[:3] == ["docker", "exec", collector_id]:
                        if "sha256sum" in args:
                            out = ("0" * 64 if failure == "collector-elf" else elf_sha) + "  " + args[-1] + "\n"
                        elif failure == "timeout":
                            raise subprocess.TimeoutExpired(args, 15, output=b"partial", stderr=b"timeout")
                    elif args[:2] == ["docker", "cp"]:
                        if args[2].startswith(target_id + ":"):
                            Path(args[-1]).write_bytes(b"runtime ELF")
                        elif failure != "missing-data":
                            Path(args[-1]).write_bytes(perf_fixture(freq=100 if failure == "low-freq" else 999))
                        else:
                            rc, err = 1, "missing"
                    elif args[:2] == ["docker", "logs"]:
                        err = "[ perf record: Captured (20 samples) ]\n"
                        if failure == "lowering-log":
                            err += "Lowering default frequency rate from 999 to 100.\n"
                    elif args[:2] == ["docker", "kill"] and failure == "sigint-failure":
                        rc, err = 1, "could not send SIGINT"
                    elif args[:2] == ["docker", "wait"]:
                        if failure in ("sigint-success", "sigint-failure"):
                            out = "130\n"
                        elif failure == "unexpected-exit":
                            out = "137\n"
                        else:
                            out = "0\n"
                    elif args[:3] == ["docker", "run", "--rm"]:
                        if "buildid-list" in args:
                            out = ("deadbeef" if failure == "build-id" else "abc123") + " /usr/local/bin/mors\n"
                        elif "script" in args:
                            out = sample.replace("1/7", "2/7") if failure == "wrong-pid" else sample
                        elif "--version" in args:
                            out = "perf version 7.0\n" if failure == "version-mismatch" else "perf version 6.1.192\n"
                        elif "-h" in args:
                            out, rc = ("--other-option\n" if failure == "no-strict-option" else "--strict-freq\n"), 129
                    elif args[:3] == ["docker", "ps", "-a"]:
                        out = ""
                    elif "-n" in args:
                        out = " GNU 0x00000014 NT_GNU_BUILD_ID\n Build ID: abc123\n"
                    return subprocess.CompletedProcess(args, rc, out, err)
                owner = DockerOwner(self.fixture, self.root, {"A": build}, image, dest, invoke)
                owner.boot = lambda *_: owner.created.append(("container", owner.db))
                owner.foreign = lambda: []
                owner.foreign_events = lambda *_args, **_kwargs: []
                owner.cgroup = lambda *_: None
                owner.logs = lambda: "\n".join(logs)
                def sql(_sql, _db, name):
                    path = dest / "raw" / name
                    path.mkdir(parents=True)
                    qid = "11111111-1111-1111-1111-111111111111"
                    stdout = "x\nlast_query_id()\n" + qid + "\n"
                    (path / "stdout.tsv").write_text(stdout)
                    if name.endswith("sample"):
                        if mode == "vector":
                            logs.append(f'{{"event":"batch_fallback","query_id":"{qid}","batch_storage":false}}')
                        logs.append(f'mors_exec query_id="{qid}" route={mode} operator=decimal_sum')
                        if failure == "sql-failure":
                            raise RuntimeError("sample failed")
                        if failure == "cancel":
                            raise KeyboardInterrupt("cancelled")
                    return SimpleNamespace(stdout=stdout)
                owner.sql = sql
                chosen = {**build, "symbols": {**symbols, "sha256": "e" * 64}} if failure == "symbols" else build
                if failure in (None, "vector-success", "sigint-success"):
                    result = profile_q6(owner, "A", mode, chosen, self.root, self.fixture, self.root)
                    self.assertEqual(result["status"], "complete")
                    self.assertEqual(result["samples"]["unattributed_samples"], 10)
                    run = next(a for a in calls if a[:3] == ["docker", "run", "-d"])
                    self.assertIn("container:" + target_id, run)
                    self.assertIn("--pull=never", run)
                    self.assertIn("PERFMON", run)
                    self.assertIn("SYS_PTRACE", run)
                    self.assertIn("-F 999", run[-1])
                    self.assertIn("--strict-freq", run[-1])
                    elf_mount = next(value for value in run if value.endswith(":/usr/local/bin/mors:ro"))
                    self.assertIn("mors.recording.elf", elf_mount)
                    self.assertNotIn("mors.symbols", elf_mount)
                    self.assertTrue((dest / "profile" / mode / "perf.data").is_file())
                    self.assertEqual((dest / "profile" / mode / "mors.symbols").read_bytes(), b"same version symbols")
                    if failure == "sigint-success":
                        harvest = json.loads((dest / "profile" / mode / "collector-harvest.json").read_text())
                        self.assertTrue(harvest["interrupt_sent"])
                        self.assertEqual(harvest["collector_exit_status"], "130")
                else:
                    with self.assertRaises((RuntimeError, ValueError, subprocess.TimeoutExpired, KeyboardInterrupt)):
                        profile_q6(owner, "A", "legacy", chosen, self.root, self.fixture, self.root)
                    status = json.loads((dest / "profile/legacy/status.json").read_text())
                    self.assertEqual(status["status"], "failed")
                    reasons = {"low-freq": "not verified 999", "lowering-log": "frequency reduction",
                               "reinspect-error": "profiler recheck failed", "reinspect-absent": "confirmed absent",
                               "unexpected-exit": "collector-wait failed", "sigint-failure": "collector-int failed",
                               "collector-elf": "collector target ELF or PID 1 mismatch",
                               "version-mismatch": "unexpected profiler version", "no-strict-option": "--strict-freq"}
                    if failure in reasons:
                        self.assertIn(reasons[failure], status["error"])
                    if failure == "build-id":
                        self.assertEqual((dest / "profile/legacy/unattributed-stacks.perf").read_text(), sample)
                    if failure in ("sql-failure", "cancel"):
                        self.assertTrue((dest / "profile/legacy/perf.data").exists())
                    if failure == "timeout":
                        self.assertTrue(json.loads((dest / "profile/legacy/collector-enable.json").read_text())["timeout"])
                    if failure == "reinspect-error":
                        for op in ("kill", "wait", "cp", "logs"):
                            self.assertTrue(any(a[:2] == ["docker", op] and any(collector_id in item for item in a) for a in calls), op)
                        harvest = json.loads((dest / "profile/legacy/collector-harvest.json").read_text())
                        self.assertEqual(harvest["verified_id"], collector_id)
                        self.assertTrue(harvest["errors"])
                        self.assertFalse(harvest["confirmed_absent"])
                        self.assertEqual(status["collector_id"], collector_id)
                        self.assertTrue((dest / "profile/legacy/perf.data").exists())
                    if failure in ("low-freq", "lowering-log"):
                        self.assertNotIn("frequency_hz", status)
                    if failure in ("version-mismatch", "no-strict-option"):
                        self.assertFalse(any(a[:3] == ["docker", "run", "-d"] for a in calls))
                    if failure == "reinspect-absent":
                        harvest = json.loads((dest / "profile/legacy/collector-harvest.json").read_text())
                        self.assertTrue(harvest["confirmed_absent"])
                        self.assertFalse(any(a[:2] == ["docker", "kill"] for a in calls))
                if failure == "collector-label":
                    # Cleanup must refuse the now-unowned profiler, while still cleaning our database.
                    original = owner.invoke
                    def unowned(args, **kwargs):
                        if args[:2] == ["docker", "inspect"] and args[2] == owner.prefix + "-perf":
                            return subprocess.CompletedProcess(args, 0, "foreign", "")
                        return original(args, **kwargs)
                    owner.invoke = unowned
                    with self.assertRaisesRegex(RuntimeError, "cleanup failed"):
                        owner.cleanup()
                    self.assertTrue(json.loads((dest / "cleanup.json").read_text())["errors"])
                else:
                    owner.cleanup()
                    self.assertFalse(json.loads((dest / "cleanup.json").read_text())["errors"])
                self.assertFalse(any("foreign" in a for a in calls if a[:3] == ["docker", "rm", "-f"]))

    def test_profile_cli_orchestrates_same_elf_and_keeps_p1_closed(self):
        client = self.root / "client.json"
        client.write_text(json.dumps({"image_id": "sha256:" + "f" * 64}))
        lock = self.root / "lock"
        lock.touch()
        build = {"revision": "a" * 40, "tree": "b" * 40, "dirty_sha256": "c" * 64,
                 "build_id": "abc123", "image_id": "sha256:" + "d" * 64, "elf": {"sha256": "e" * 64}}
        owners, modes = [], []
        class Owner:
            def __init__(self, fixture, root, builds, client_image, output):
                self.label = "w4.owner=test"
                self.output = output
                self.cleaned = False
                owners.append(self)
            def preflight(self): pass
            def create(self): pass
            def stop(self): pass
            def cleanup(self): self.cleaned = True
            def text(self, *_args): return PERF_IMAGE + " linux/arm64"
        def capture(_owner, arm, mode, *_args):
            modes.append((arm, mode))
            return {"mode": mode, "status": "complete"}
        def args(name):
            return SimpleNamespace(evidence=self.root / name, fixture_manifest=self.manifest, client_manifest=client,
                                   lock_file=lock, baseline_build=self.root / "a", candidate_build=self.root / "b")
        with patch("w4_sf1.profile_q6", side_effect=capture):
            self.assertEqual(run_profile(args("profile-run"), Owner, lambda _: build), 0)
            self.assertEqual(modes, [("A", "legacy"), ("B", "vector")])
            verdict = json.loads((self.root / "profile-run/gate.json").read_text())
            self.assertTrue(verdict["passed"])
            self.assertFalse(verdict["p1_passed"])
            self.assertEqual(verdict["tables"]["status"], "failed")
            self.assertTrue(owners[-1].cleaned)

        argv = ["w4_sf1.py", "--fixture-manifest", str(self.manifest), "--evidence", str(self.root / "cli"),
                "--client-manifest", str(client), "--baseline-build", "a", "--candidate-build", "b",
                "--lock-file", str(lock), "--mode", "profile", "--gate", "profile"]
        with patch.object(sys, "argv", argv), patch("w4_sf1.run_profile", return_value=0) as entry:
            self.assertEqual(main(), 0)
            self.assertEqual(entry.call_args.args[0].mode, "profile")
            mismatch = {**build, "elf": {"sha256": "f" * 64}}
            self.assertEqual(run_profile(args("profile-mismatch"), Owner,
                             lambda path: build if path.name == "a" else mismatch), 1)
            self.assertIn("different ELFs", (self.root / "profile-mismatch/gate.json").read_text())
            self.assertTrue(owners[-1].cleaned)

    def test_build_version_and_image_elf_checks(self):
        elf = self.file("mors", b"ELF")
        symbols = self.file("symbols", b"ELF symbols")
        image = "sha256:" + "a" * 64
        revision = "b" * 40
        source = self.file("source.json", json.dumps({"revision": revision, "tree": "c" * 40,
                           "archive_sha256": sha(b"archive"), "tracked_diff_sha256": sha(b""),
                           "new_file_sha256": {}}).encode())
        build = {"revision": revision, "tree": "c" * 40, "dirty_sha256": sha(b""), "source": source,
                 "image_id": image, "elf": elf, "symbols": symbols, "build_id": "abc123"}
        manifest = self.root / "build.json"
        manifest.write_text(json.dumps(build))

        def command(args):
            if args[0] == "git":
                if "archive" in args:
                    Path(args[args.index("--output") + 1]).write_bytes(b"archive")
                    return ""
                return "c" * 40
            if args[0].endswith("readelf"):
                return {"-h": "ELF64 AArch64", "-n": "  GNU  0x00000014 NT_GNU_BUILD_ID (unique build ID bitstring)\n    Build ID: abc123", "-sW": "FUNC 1 _ZN11mors_kernel3foo"}[args[1]]
            if "inspect" in args:
                return f"{image} linux/arm64 {revision}"
            return elf["sha256"] + " /usr/local/bin/mors"

        validated = validate_build(manifest, command)
        self.assertEqual(validated["validated_source"]["archive_sha256"], sha(b"archive"))
        validate_pair(build, dict(build))
        with self.assertRaisesRegex(ValueError, "different ELFs"):
            validate_pair(build, {**build, "elf": {**elf, "sha256": "f" * 64}})
        def wrong(args):
            if "inspect" in args:
                return f"{image} linux/arm64 {'e' * 40}"
            return command(args)
        with self.assertRaisesRegex(ValueError, "revision mismatch"):
            validate_build(manifest, wrong)
        def wrong_elf(args):
            return "0" * 64 if args[:2] == ["docker", "run"] else command(args)
        with self.assertRaisesRegex(ValueError, "image ELF"):
            validate_build(manifest, wrong_elf)
        def go_id(args):
            return "  Go 0x00000014 GO BUILDID\n    Build ID: abc123" if "-n" in args else command(args)
        with self.assertRaisesRegex(ValueError, "GNU build ID"):
            validate_build(manifest, go_id)
        def wrong_archive(args):
            result = command(args)
            if "archive" in args:
                Path(args[args.index("--output") + 1]).write_bytes(b"other archive")
            return result
        with self.assertRaisesRegex(ValueError, "source archive"):
            validate_build(manifest, wrong_archive)
        def wrong_symbols(args):
            return "1: FUNC GLOBAL DEFAULT UND mors_kernel_missing" if "-sW" in args else command(args)
        with self.assertRaisesRegex(ValueError, "no function symbols"):
            validate_build(manifest, wrong_symbols)
        build["dirty_sha256"] = "d" * 64
        manifest.write_text(json.dumps(build))
        with self.assertRaisesRegex(ValueError, "clean committed"):
            validate_build(manifest, command)

    def test_failed_round_keeps_records_and_cleans_up(self):
        lock = self.root / "lock"
        lock.touch()
        calls = []
        def execute(record, output):
            calls.append(record.copy())
            (output / "raw.log").write_text("raw evidence")
            return {"exit": 1}
        result = run_pair({"evidence": self.root / "run", "lock_file": lock}, execute,
                          lambda: calls.append("cleaned"))
        self.assertEqual(result["status"], "failed")
        self.assertEqual(calls[-1], "cleaned")
        self.assertTrue((self.root / "run/raw.log").exists())
        self.assertEqual(json.loads((self.root / "run/records.json").read_text())[0]["exit"], 1)

    def test_command_exception_still_cleans_up(self):
        lock = self.root / "lock"
        lock.touch()
        cleaned = []
        def fail(*_):
            raise RuntimeError("command failed")
        result = run_pair({"evidence": self.root / "run", "lock_file": lock}, fail,
                          lambda: cleaned.append(True))
        self.assertEqual(result["status"], "failed")
        self.assertEqual(cleaned, [True])
        self.assertIn("command failed", (self.root / "run/records.json").read_text())

    def test_coordinator_visits_aa_and_ab_ba_ab(self):
        lock = self.root / "lock"
        lock.touch()
        visited = []
        def execute(record, _output):
            if record["query"] == "q1":
                visited.append((record["round"], record["arm"], record["phase"]))
            return {"exit": 0}
        cleaned = []
        result = run_pair({"evidence": self.root / "run", "lock_file": lock}, execute,
                          lambda: cleaned.append(True))
        self.assertEqual(result["status"], "completed_unverified")
        expected = [(n, arm, phase) for n, order in [(0, "AB"), *enumerate(ORDER, 1)]
                    for arm in order for phase in ("warmup", "measured")]
        self.assertEqual(visited, expected)
        self.assertEqual(len(json.loads((self.root / "run/records.json").read_text())), 352)
        self.assertEqual(cleaned, [True])

    def test_cli_never_releases_gate_from_normalized_records(self):
        records = self.out / "records.json"
        records.write_text(json.dumps(self.records()))
        for gate in ("coverage", "p1"):
            dest = self.root / gate
            argv = ["w4_sf1.py", "--fixture-manifest", str(self.manifest), "--records", str(records),
                    "--evidence", str(dest), "--gate", gate, "--target-vector", "q6"]
            with patch.object(sys, "argv", argv), contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(main(), 1)
            verdict = json.loads((dest / "gate.json").read_text())
            self.assertTrue(verdict["normalized_records"]["passed"])
            self.assertFalse(verdict["passed"])

    def test_cli_checks_both_builds_under_explicit_lock(self):
        records = self.out / "records.json"
        records.write_text(json.dumps(self.records()))
        lock = self.root / "lock"
        lock.touch()
        build = {"revision": "a" * 40, "tree": "b" * 40, "dirty_sha256": "c" * 64,
                 "build_id": "build", "image_id": "sha256:" + "d" * 64,
                 "elf": {"sha256": "e" * 64}}
        argv = ["w4_sf1.py", "--fixture-manifest", str(self.manifest), "--records", str(records),
                "--evidence", str(self.root / "gate"), "--gate", "coverage", "--target-vector", "q6",
                "--baseline-build", "left.json", "--candidate-build", "right.json", "--lock-file", str(lock)]
        with patch.object(sys, "argv", argv), patch("w4_sf1.validate_build", return_value=build) as check:
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(main(), 1)
        self.assertEqual(check.call_count, 2)
        verdict = json.loads((self.root / "gate/gate.json").read_text())
        self.assertEqual(verdict["build_preflight"]["elf_sha256"], "e" * 64)
        self.assertFalse(verdict["passed"])

    def test_routes_require_statement_identity_and_unambiguous_event(self):
        qid = "11111111-1111-1111-1111-111111111111"
        event = f"mors_exec query_id={qid} route=vector operator=decimal_sum"
        self.assertEqual(route_from_events(event, qid)[0], "vector")
        self.assertEqual(route_from_events(f'mors_exec query_id="{qid}" route=vector operator=decimal_sum', qid)[0], "vector")
        self.assertIsNone(route_from_events(event, "22222222-2222-2222-2222-222222222222")[0])
        self.assertIsNone(route_from_events(f'query_id={qid} route=vector operator=decimal_sum', qid)[0])
        self.assertIsNone(route_from_events(event + f"\nmors_exec query_id={qid} route=legacy", qid)[0])
        fallback = f'{{"event":"batch_fallback","query_id":"{qid}","batch_storage":false}}'
        self.assertEqual(route_from_events(fallback, qid), ("legacy", [fallback]))
        self.assertEqual(route_from_events(fallback + "\n" + event, qid), ("vector", [event]))
        self.assertEqual(route_from_events(fallback, qid, allow_batch_fallback=False), (None, []))

    def test_real_boot_argv_and_label_scoped_cleanup(self):
        calls = []
        image = "sha256:" + "a" * 64
        elf = sha(b"runtime ELF")
        runtime_id = "abc123"
        owner = None
        def invoke(args, **kwargs):
            calls.append((args, kwargs))
            if args[:3] == ["docker", "inspect", owner.db] and "OOM=" not in args[-1]:
                run = next(args for args, _ in reversed(calls) if args[:3] == ["docker", "run", "-d"] and owner.db in args)
                env = [run[i + 1] for i, arg in enumerate(run[:-1]) if arg == "-e" and "=" in run[i + 1]]
                value = {"image": image, "cpus": 2000000000, "memory": 4294967296, "swap": 4294967296,
                         "user": "10001:10001", "env": env + ["MORS_PASSWORD=hidden"], "state": "running", "oom": False}
                return subprocess.CompletedProcess(args, 0, json.dumps(value), "")
            if args[:4] == ["docker", "exec", "-i", owner.mysql]:
                sql = kwargs.get("input", "")
                return subprocess.CompletedProcess(args, 0, "REPEATABLE-READ\n" if "isolation" in sql else "1\n", "")
            if args[:3] == ["docker", "exec", owner.db]:
                return subprocess.CompletedProcess(args, 0, elf + "  /usr/local/bin/mors\n", "")
            if args[:2] == ["docker", "cp"]:
                Path(args[-1]).write_bytes(b"runtime ELF")
            if "-n" in args:
                return subprocess.CompletedProcess(args, 0, f" GNU 0x00000014 NT_GNU_BUILD_ID\n Build ID: {runtime_id}\n", "")
            if args[:3] == ["docker", "ps", "-a"]:
                return subprocess.CompletedProcess(args, 0, "", "")
            if args[:2] == ["docker", "inspect"]:
                return subprocess.CompletedProcess(args, 0, owner.token, "")
            return subprocess.CompletedProcess(args, 0, "ok", "")
        owner = DockerOwner(self.fixture, self.root, {"A": {"image_id": image, "elf": {"sha256": elf}, "build_id": "abc123"}},
                            image, self.out, invoke)
        with patch("w4_sf1.time.sleep"):
            owner.boot("A", "legacy", False)
            owner.boot("A", "legacy", True, detail_diagnostic=True)
            owner.boot("A", "legacy", True, scan_diagnostic=True, detail_diagnostic=True, q15_diagnostic=True)
            # Stop inspects each exact owned label before removing.
            def labels(args, **kwargs):
                if args[:2] == ["docker", "inspect"]:
                    calls.append((args, kwargs))
                    return subprocess.CompletedProcess(args, 0, owner.token, "")
                return invoke(args, **kwargs)
            owner.invoke = labels
            owner.stop()
            owner.cleanup()
        runs = [args for args, _ in calls if args[:3] == ["docker", "run", "-d"]]
        self.assertEqual(len(runs), 6)
        self.assertIn("--pull=never", runs[0])
        self.assertIn(owner.label, runs[0])
        self.assertIn("4g", runs[0])
        self.assertIn("MORS_PARALLEL_WORKERS=2", runs[0])
        self.assertNotIn("MORS_BATCH_TELEMETRY=1", runs[0])
        self.assertIn("MORS_BATCH_TELEMETRY=1", runs[2])
        for name in ("MORS_EXEC_ROUTE_TRACE", "MORS_SCAN_DIAGNOSTIC", "MORS_CTE_TELEMETRY"):
            self.assertIn(name + "=1", runs[4])
        for name in ("MORS_BATCH_TELEMETRY", "MORS_BATCH_OPERATOR_TRACE", "MORS_JOIN_EVENTS"):
            self.assertNotIn(name + "=1", runs[4])
        print("stub formal argv:", json.dumps(runs[0]))
        print("stub q9 argv:", json.dumps(runs[2]))
        print("stub q15 argv:", json.dumps(runs[4]))
        removes = [args for args, _ in calls if args[:3] == ["docker", "rm", "-f"]]
        self.assertEqual({args[-1] for args in removes}, {owner.db, owner.mysql})
        self.assertNotIn("MORS_PASSWORD=hidden", (self.out / "runtime-1.json").read_text())
        self.assertNotIn("MORS_PASSWORD=hidden", (self.out / "commands.jsonl").read_text())
        runtime_id = "deadbeef"
        with patch("w4_sf1.time.sleep"):
            owner.invoke = invoke
            with self.assertRaisesRegex(RuntimeError, "running GNU build ID mismatch"):
                owner.boot("A", "legacy", False)
            owner.invoke = labels
            owner.cleanup()

    def test_cleanup_refuses_unowned_label(self):
        calls = []
        def invoke(args, **kwargs):
            calls.append(args)
            if args[:3] == ["docker", "ps", "-a"]:
                return subprocess.CompletedProcess(args, 0, "", "")
            return subprocess.CompletedProcess(args, 0, "different-owner", "")
        owner = DockerOwner(self.fixture, self.root, {}, "image", self.out, invoke)
        owner.created.append(("container", "foreign"))
        with self.assertRaisesRegex(RuntimeError, "cleanup failed"):
            owner.cleanup()
        self.assertFalse(any(args[:3] == ["docker", "rm", "-f"] for args in calls))

    def test_query_timeout_preserves_raw_output(self):
        def invoke(args, **kwargs):
            raise subprocess.TimeoutExpired(args, 1, output=b"partial", stderr=b"timeout")
        owner = DockerOwner(self.fixture, self.root, {}, "image", self.out, invoke)
        with self.assertRaises(subprocess.TimeoutExpired):
            owner.sql("SELECT 1", None, "timeout", timeout=1)
        self.assertEqual((self.out / "raw/timeout/stdout.tsv").read_text(), "partial")
        self.assertTrue(json.loads((self.out / "raw/timeout/status.json").read_text())["timeout"])

    def test_fixture_loader_uses_fixed_data_paths_and_checks_counts(self):
        image = "sha256:" + "a" * 64
        owner = DockerOwner(self.fixture, self.root, {}, image, self.out)
        commands, statements, sequence = [], [], []
        def text(*args, **kwargs):
            commands.append(args)
            if args[:2] == ("exec", owner.db):
                sequence.append("seal")
            if args[:2] == ("image", "inspect"):
                return image + " linux/arm64"
            if args[:2] == ("exec", owner.db):
                return "42 /var/lib/mors/column-objects\n2"
            return "ok"
        def sql(statement, database, name, **kwargs):
            statements.append((statement, name))
            sequence.append(name)
            if name.startswith("count-"):
                from w4_sf1 import ROW_COUNTS
                return SimpleNamespace(stdout=str(ROW_COUNTS[name.split("-")[-1]]))
            return SimpleNamespace(stdout="")
        owner.text = text
        owner.sql = sql
        owner.boot = lambda *_: None
        owner.stop = lambda: None
        with patch("w4_sf1.time.sleep"):
            owner.create()
        loads = [sql for sql, name in statements if name.startswith("setup-") and " INFILE " in sql]
        self.assertEqual(len(loads), 16)
        self.assertTrue(all("FIELDS TERMINATED BY '|'" in sql and "parallel 'true'" in sql for sql in loads))
        self.assertTrue(any("/tpch-data/lineitem.tbl" in sql for sql in loads))
        self.assertTrue(any(args[:3] == ("network", "create", "--internal") for args in commands))
        self.assertEqual(json.loads((self.out / "row-counts-A.json").read_text())["lineitem"], 6001215)
        self.assertLess(sequence.index("seal"), sequence.index("count-A-region"))
        self.assertEqual([name.removeprefix("setup-A-") for _, name in statements if name.startswith("setup-A-")],
                         ["ddl", "region", "nation", "part", "supplier", "partsupp", "customer", "orders", "lineitem"])

    def test_cgroup_checks_real_quota_and_no_swap(self):
        fields = {"cpu.max": "200000 100000", "cpu.stat": "usage_usec 5", "memory.max": "4294967296",
                  "memory.swap.max": "0", "memory.current": "1", "memory.peak": "2", "memory.events": "oom 0",
                  "io.stat": "", "cpu.pressure": "some avg10=0", "io.pressure": "some avg10=0",
                  "memory.pressure": "some avg10=0"}
        owner = DockerOwner(self.fixture, self.root, {}, "image", self.out)
        def response(*_args, **_kwargs):
            return SimpleNamespace(stdout="".join(f"[{key}]\n{value}\n" for key, value in fields.items()))
        owner.docker = response
        owner.cgroup("ok.txt")
        fields["memory.swap.max"] = "100"
        with self.assertRaisesRegex(RuntimeError, "cgroup limits"):
            owner.cgroup("bad.txt")

    def test_preflight_rejects_foreign_running_container(self):
        calls = []
        def invoke(args, **kwargs):
            calls.append(args)
            if args == ["docker", "context", "show"]:
                out = "colima\n"
            elif args[:5] == ["colima", "ssh", "--", "date", "-u"]:
                out = str(int(time.time())) + "\n"
            elif args[:2] == ["colima", "ssh"]:
                out = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/disk 9999999 1 9000000 1% /\n"
            elif args[:2] == ["docker", "ps"]:
                out = json.dumps({"Names": "other-app", "Labels": ""}) + "\n"
            else:
                out = "arm64 8 8000000000\n"
            return subprocess.CompletedProcess(args, 0, out, "")
        owner = DockerOwner(self.fixture, self.root, {}, "image", self.out, invoke)
        with patch("w4_sf1.shutil.disk_usage", return_value=SimpleNamespace(free=100 * 1024**3)):
            with self.assertRaisesRegex(RuntimeError, "exclusive benchmark window"):
                owner.preflight()
        self.assertFalse(any(args[:2] == ["docker", "run"] for args in calls))

    def test_event_window_includes_clock_skew_and_filters_own_label(self):
        calls = []
        owner = DockerOwner(self.fixture, self.root, {}, "image", self.out)
        def text(*args, **kwargs):
            calls.append(args)
            return "\n".join((json.dumps({"w4.owner": owner.token}), json.dumps({"name": "other"})))
        owner.text = text
        foreign = owner.foreign_events("2026-12-04T00:00:10Z", "2026-12-04T00:00:20Z", margin_seconds=3)
        self.assertEqual(foreign, [{"name": "other"}])
        self.assertIn("2026-12-04T00:00:07+00:00", calls[0])
        self.assertIn("2026-12-04T00:00:23+00:00", calls[0])

    def test_live_execution_routes_missing_and_contamination(self):
        client = self.root / "client.json"
        client.write_text(json.dumps({"image_id": "sha256:" + "f" * 64}))
        lock = self.root / "lock"
        lock.touch()
        build = {"revision": "a" * 40, "tree": "b" * 40, "dirty_sha256": "c" * 64,
                 "build_id": "id", "image_id": "sha256:" + "d" * 64, "elf": {"sha256": "e" * 64}}
        created = []
        class FakeOwner:
            contaminate = False
            emit = False
            mismatch = False
            fail_strict = False
            interrupt_strict = False
            interrupt_q6_count = False
            late_detail_route = False
            parent = "a" * 40
            def __init__(self, fixture, root, builds, client, output):
                self.output = output
                self.db = "fake"
                self.mode = "legacy"
                self.label = "w4.owner=test"
                self.last = ""
                self.seq = 0
                self.cleaned = False
                created.append(self)
            def preflight(self): pass
            def create(self): pass
            def command(self, args):
                self.command_args = args
                return SimpleNamespace(stdout=self.parent + "\n")
            def boot(self, arm, mode, diagnostic, *, scan_diagnostic=False, detail_diagnostic=False, q15_diagnostic=False):
                self.arm, self.mode, self.diagnostic = arm, mode, diagnostic
                self.scan_diagnostic = scan_diagnostic
                self.detail_diagnostic = detail_diagnostic
            def stop(self): pass
            def cleanup(self): self.cleaned = True
            def foreign(self): return []
            def foreign_events(self, *_, **_kwargs): return ["other"] if self.contaminate else []
            def cgroup(self, name): (self.output / name).write_text("[cpu.stat]\nusage_usec 123\n")
            def text(self, *_): return "running OOM=false"
            def logs(self): return self.last
            def collect_scan(self, qid, path):
                path.write_bytes(self.last.encode())
                return scan_events(path.read_bytes(), qid)
            def collect_detail(self, query, qid, path):
                if self.late_detail_route:
                    route = "vector" if self.mode in ("vector", "auto") else "legacy"
                    self.last += f'mors_exec query_id="{qid}" route={route} operator={query}_operator\n'
                path.write_bytes(self.last.encode())
                raise ValueError("missing detail terminal")

            def sql(self, sql, database, name):
                dest = self.output / "raw" / name
                dest.mkdir(parents=True)
                (dest / "statement.sql").write_text(sql)
                self.seq += 1
                qid = str(uuid.UUID(int=self.seq))
                stdout = f"x\nlast_query_id()\n{qid}\n"
                (dest / "stdout.tsv").write_text(stdout)
                if self.diagnostic and self.emit:
                    query = "q6" if name.startswith("q6-count-") else name.split("-")[-1]
                    route = "vector" if self.mode == "vector" or (self.mode == "auto" and query in ("q6", "q9", "q15")) else "legacy"
                    operator = "wrong" if self.mode == "vector" and self.mismatch and query == "q9" else query + "_operator"
                    if not (self.detail_diagnostic and self.late_detail_route):
                        self.last += f'mors_exec query_id="{qid}" route={route} operator={operator}\n'
                    if self.scan_diagnostic:
                        assert query in ("q6", "q15")
                        self.last += scan_line(qid, "role=statement event_seq=1 strict_cold_candidate=false").decode()
                        self.last += scan_line(qid, "role=terminal event_seq=2 evidence_status=complete dropped=0 strict_cold_eligible=false").decode()
                    if self.mode == "vector" and query == "q9" and self.interrupt_strict:
                        raise KeyboardInterrupt("cancelled")
                    if name.startswith("q6-count-") and self.interrupt_q6_count:
                        raise KeyboardInterrupt("count cancelled")
                    if self.mode == "vector" and query == "q9" and self.fail_strict:
                        raise RuntimeError("strict query failed")
                return SimpleNamespace(stdout=stdout)
        def args(dest):
            return SimpleNamespace(evidence=dest, fixture_manifest=self.manifest, client_manifest=client,
                                   target_vector="q6,q9,q15", lock_file=lock, baseline_build=self.root / "a",
                                   candidate_build=self.root / "b", gate="coverage")
        self.assertEqual(run_live(args(self.root / "live"), FakeOwner, lambda _: build), 1)
        gate = json.loads((self.root / "live/gate.json").read_text())
        self.assertTrue(gate["timing_complete"])
        self.assertEqual(len(gate["route_gaps"]), 69)
        run = json.loads((self.root / "live/run.json").read_text())
        self.assertEqual(len(run["records"]), 352)
        self.assertEqual(len(run["suites"]), 16)
        self.assertTrue(created[-1].cleaned)
        FakeOwner.contaminate = True
        self.assertEqual(run_live(args(self.root / "contaminated"), FakeOwner, lambda _: build), 1)
        run = json.loads((self.root / "contaminated/run.json").read_text())
        self.assertEqual(run["status"], "failed")
        self.assertEqual(run["records"][0]["foreign_events"], ["other"])
        self.assertTrue(created[-1].cleaned)
        FakeOwner.contaminate = False
        FakeOwner.emit = True
        self.assertEqual(run_live(args(self.root / "complete"), FakeOwner, lambda _: build), 0)
        gate = json.loads((self.root / "complete/gate.json").read_text())
        self.assertTrue(gate["coverage_passed"])
        self.assertEqual(gate["route_gaps"], [])
        self.assertEqual(gate["tables"]["status"], "failed")
        count_args = args(self.root / "count")
        count_args.gate = "p1"
        self.assertEqual(run_q6_count(count_args, FakeOwner, lambda _: build), 1)
        count = json.loads((count_args.evidence / "q6-count.json").read_text())
        self.assertEqual([(r["round"], r["arm"]) for r in count["records"] if r["phase"] == "measured"],
                         [(1, "A"), (1, "B"), (2, "B"), (2, "A"), (3, "A"), (3, "B"), ("strict", "B")])
        self.assertEqual(len(count["records"]), 14)
        self.assertTrue(all(r.get("result_sha256") and r.get("raw_sha256") and r["gaps"] for r in count["records"]))
        self.assertTrue(all(r.get("cgroup_cpu_usage_ns") == 0 for r in count["records"]))
        self.assertTrue((count_args.evidence / "q6-scan.tsv").exists())
        header = (count_args.evidence / "q6-scan.tsv").read_text().splitlines()[0].split("\t")
        self.assertIn("repeated_read_bytes", header)
        self.assertIn("hot_inclusive_cpu_ns", header)
        self.assertIn("statement_hot_delivered_rows", header)
        self.assertFalse(json.loads((count_args.evidence / "gate.json").read_text())["passed"])
        FakeOwner.interrupt_q6_count = True
        interrupted_args = args(self.root / "count-interrupted")
        interrupted_args.gate = "p1"
        self.assertEqual(run_q6_count(interrupted_args, FakeOwner, lambda _: build), 1)
        interrupted = json.loads((interrupted_args.evidence / "q6-count.json").read_text())
        self.assertEqual(interrupted["status"], "failed")
        self.assertTrue((interrupted_args.evidence / interrupted["records"][0]["raw_path"]).exists())
        self.assertTrue(created[-1].cleaned)
        FakeOwner.interrupt_q6_count = False
        FakeOwner.contaminate = True
        polluted_args = args(self.root / "count-polluted")
        polluted_args.gate = "p1"
        self.assertEqual(run_q6_count(polluted_args, FakeOwner, lambda _: build), 1)
        polluted = json.loads((polluted_args.evidence / "q6-count.json").read_text())
        self.assertTrue(any("contaminated" in str(row["gaps"]) for row in polluted["records"]))
        FakeOwner.contaminate = False
        p1 = args(self.root / "p1")
        p1.gate = "p1"
        FakeOwner.late_detail_route = True
        self.assertEqual(run_live(p1, FakeOwner, lambda _: build), 1)
        FakeOwner.late_detail_route = False
        run = json.loads((p1.evidence / "run.json").read_text())
        self.assertTrue(all(row["confirmed"] for key, row in run["diagnostics"].items()
                            if key.rsplit("/", 1)[-1] in ("q9", "q15")))
        captured = {key: row["scan_evidence"] for key, row in run["diagnostics"].items()
                    if "scan_evidence" in row}
        self.assertEqual(set(captured), {f"{arm}/{mode}/{query}" for arm, mode in
                                        (("A", "legacy"), ("B", "legacy"), ("B", "auto"), ("B", "vector"))
                                        for query in ("q6", "q15")})
        for scan in captured.values():
            self.assertEqual(scan["events"], 2)
            self.assertFalse(scan["strict_cold"])
            self.assertEqual(sha((p1.evidence / scan["path"]).read_bytes()), scan["sha256"])
        details = json.loads((p1.evidence / "diagnostic-tables.json").read_text())
        self.assertEqual(len(details['tables']['q9']), 4)
        self.assertEqual(len(details['tables']['q15']), 4)
        self.assertTrue(all(row['status'] == 'rejected' for query in ('q9', 'q15') for row in details['tables'][query]))
        self.assertTrue(all("collection_error" in row for row in json.loads(
            (p1.evidence / "diagnostic-records.json").read_text())))
        FakeOwner.mismatch = True
        self.assertEqual(run_live(args(self.root / "mismatch"), FakeOwner, lambda _: build), 1)
        gate = json.loads((self.root / "mismatch/gate.json").read_text())
        self.assertEqual(gate["strict_operator_gaps"], ["q9"])
        self.assertTrue(created[-1].cleaned)
        FakeOwner.mismatch = False
        FakeOwner.fail_strict = True
        self.assertEqual(run_live(args(self.root / "strict-failure"), FakeOwner, lambda _: build), 1)
        row = json.loads((self.root / "strict-failure/run.json").read_text())["diagnostics"]["B/vector/q9"]
        self.assertIn("strict query failed", row["error"])
        self.assertTrue((self.root / "strict-failure" / row["event_path"]).exists())
        self.assertTrue(created[-1].cleaned)
        FakeOwner.fail_strict = False
        FakeOwner.interrupt_strict = True
        self.assertEqual(run_live(args(self.root / "cancelled"), FakeOwner, lambda _: build), 1)
        row = json.loads((self.root / "cancelled/run.json").read_text())["diagnostics"]["B/vector/q9"]
        self.assertIn("cancelled", row["error"])
        self.assertTrue((self.root / "cancelled" / row["event_path"]).exists())
        self.assertTrue(created[-1].cleaned)
        FakeOwner.interrupt_strict = False
        parent_args = args(self.root / "drift")
        parent_args.mode = "parent-drift"
        candidate = {**build, "revision": "b" * 40, "elf": {"sha256": "f" * 64}}
        self.assertEqual(run_live(parent_args, FakeOwner, lambda path: build if path == parent_args.baseline_build else candidate), 0)
        gate = json.loads((self.root / "drift/gate.json").read_text())
        self.assertEqual(gate["gate"], "parent-drift")
        self.assertFalse(gate["coverage_passed"])
        self.assertEqual(gate["tables"]["status"], "failed")
        self.assertTrue(created[-1].cleaned)
        comparison = json.loads((self.root / "drift/drift.json").read_text())
        self.assertEqual(len(comparison["queries"]), 22)
        self.assertEqual(len(comparison["suites"]), 12)
        parent_args.evidence = self.root / "drift-no-routes"
        FakeOwner.emit = False
        self.assertEqual(run_live(parent_args, FakeOwner, lambda path: build if path == parent_args.baseline_build else candidate), 1)
        self.assertEqual(len(json.loads((self.root / "drift-no-routes/gate.json").read_text())["route_gaps"]), 44)
        self.assertTrue(created[-1].cleaned)
        parent_args.evidence = self.root / "wrong-parent"
        FakeOwner.parent = "c" * 40
        self.assertEqual(run_live(parent_args, FakeOwner, lambda path: build if path == parent_args.baseline_build else candidate), 1)
        self.assertIn("first parent", (self.root / "wrong-parent/gate.json").read_text())
        self.assertTrue(created[-1].cleaned)


if __name__ == "__main__":
    unittest.main()
