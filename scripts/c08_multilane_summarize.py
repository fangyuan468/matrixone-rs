from collections import defaultdict
from pathlib import Path
import argparse
import re
import sys
CONFIGS = ("default", "1", "2", "4")
REPEATS = range(1, 6)
REQUESTED_LIMITS = {
    "default": 2,
    "1": 1,
    "2": 2,
    "4": 4,
}
METRIC_LABELS = {
    "cold_scan_aggregate",
    "hash_join_memory",
    "hash_join_forced_spill",
    "order_by_memory",
    "order_by_forced_spill",
    "order_by_limit_offset",
    "order_by_after_failure",
    "correlated_exists",
    "correlated_in",
    "correlated_scalar",
    "cancel_reexecute",
}
PARALLEL_INPUT_LABELS = {
    "cold_scan_aggregate",
    "order_by_memory",
    "order_by_forced_spill",
    "order_by_limit_offset",
    "order_by_after_failure",
}
HASH_JOIN_LABELS = {"hash_join_memory", "hash_join_forced_spill"}
CORRELATED_LABELS = {"correlated_exists", "correlated_in", "correlated_scalar"}
CANCEL_LABELS = {
    "hash_join_cancel",
    "order_by_cancel",
    "correlated_exists_cancel",
    "correlated_in_cancel",
    "correlated_scalar_cancel",
}
BUDGET_LABELS = CORRELATED_LABELS
BOUNDARY_LABELS = HASH_JOIN_LABELS
RERUN_TO_METRIC = {
    "hash_join_cancel_rerun": "hash_join_memory",
    "order_by_cancel_rerun": "order_by_forced_spill",
    "correlated_exists_rerun": "correlated_exists",
    "correlated_exists_cancel_rerun": "correlated_exists",
    "correlated_in_rerun": "correlated_in",
    "correlated_in_cancel_rerun": "correlated_in",
    "correlated_scalar_rerun": "correlated_scalar",
    "correlated_scalar_cancel_rerun": "correlated_scalar",
}
RESULT_LABELS = METRIC_LABELS | set(RERUN_TO_METRIC)

METRIC_RE = re.compile(
    r"^C08_METRIC label=(?P<label>\S+) requested_workers=(?P<requested>\S+) "
    r"effective_workers=(?P<effective>\d+) wall_ns=(?P<wall>\d+) rows=(?P<rows>\d+) "
    r"result_sha256=(?P<hash>\S+) workers_used=(?P<workers>\d+) "
    r"max_active_permits=(?P<max_active>\d+) active_permits=(?P<active>\d+) "
    r"budget_peak=(?P<budget_peak>\d+) budget_used=(?P<budget_used>\d+) "
    r"spill_partitions=(?P<spill_partitions>\d+) spill_bytes=(?P<spill_bytes>\d+) "
    r"runtime_filters=(?P<runtime_filters>\d+) rf_pruned_rows=(?P<rf_pruned_rows>\d+) "
    r"sort_spilled=(?P<sort_spilled>\S+) object_cache_delta=(?P<cache>\([^)]*\)) "
    r"cpu_wait_delta=(?P<wait>\([^)]*\)) "
    r"subquery_builds=(?P<subquery_builds>\d+) "
    r"dependent_plans=(?P<dependent_plans>\d+) "
    r"subquery_probes=(?P<subquery_probes>\d+) "
    r"batch_exists_rows=(?P<batch_exists_rows>\d+) "
    r"batch_mark_rows=(?P<batch_mark_rows>\d+)$",
    re.MULTILINE,
)
RESULT_RE = re.compile(
    r"^C08_RESULT label=(?P<label>\S+) rows=(?P<rows>\d+) "
    r"result_sha256=(?P<hash>\S+) columns_sha256=(?P<columns>\S+) "
    r"schema_sha256=(?P<schema>\S+)$",
    re.MULTILINE,
)
RESOURCE_RE = re.compile(
    r"^C08_RESOURCE label=(?P<label>\S+) spill_used_after=(?P<spill>\d+)$",
    re.MULTILINE,
)
FIXTURE_RE = re.compile(
    r"C08_FIXTURE requested_workers=(?P<requested>\S+) "
    r"available_workers=(?P<available>\d+) "
    r"effective_workers=(?P<effective>\d+) "
    r"cold_blocks=(?P<cold_blocks>\d+) sort_blocks=(?P<sort_blocks>\d+) "
    r"cold_rows=\d+ build_rows=\d+ probe_rows=\d+ sort_rows=\d+ outer_rows=\d+ inner_rows=\d+$"
)
WORKER_ASSERT_RE = re.compile(
    r"C08_WORKER_ASSERT label=(?P<label>\S+) requested_workers=(?P<requested>\S+) "
    r"available_workers=(?P<available>\d+) effective_workers=(?P<effective>\d+) "
    r"fixture_blocks=(?P<blocks>\d+) workers_used=(?P<workers>\d+)"
)
FAIRNESS_RE = re.compile(
    r"^C08_FAIRNESS config=(?P<config>\S+) concurrency=(?P<concurrency>\d+) requested_workers=(?P<requested>\S+) "
    r"available_workers=(?P<available>\d+) effective_workers=(?P<effective>\d+) "
    r"fixture_blocks=(?P<blocks>\d+) launch_barrier_passed=(?P<barrier>true|false) "
    r"launch_policy=(?P<policy>\S+) launch_order=\[(?P<launch_order>[0-9, ]*)\] "
    r"entered_order=\[(?P<entered_order>[0-9, ]*)\] "
    r"single_query_ms=(?P<single_query_ms>\d+(?:\.\d+)?) deadline_ms=(?P<deadline_ms>\d+(?:\.\d+)?) "
    r"index0_entered_ns=(?P<index0_entered>\d+) index0_cancelled_ns=(?P<index0_cancelled>\d+) "
    r"index0_finished_ns=(?P<index0_finished>\d+) "
    r"results=.* active_permits=(?P<active>\d+)$",
    re.MULTILINE,
)
FAIR_QUERY_RE = re.compile(
    r"^C08_FAIR_QUERY config=(?P<config>\S+) requested_workers=(?P<requested>\S+) "
    r"available_workers=(?P<available>\d+) effective_workers=(?P<effective>\d+) "
    r"concurrency=(?P<concurrency>\d+) index=(?P<index>\d+) "
    r"launch_seq=(?P<launch_seq>\d+) launch_ns=(?P<launch_ns>\d+) "
    r"entered_seq=(?P<entered_seq>\d+) entered_ns=(?P<entered>\d+) "
    r"cancelled_ns=(?P<cancelled>Some\(\d+\)|None) "
    r"finished_ns=(?P<finished>\d+) rows=(?P<rows>Some\(\d+\)|None) "
    r"error_code=(?P<error>Some\(\d+\)|None) "
    r"result_sha256=(?P<hash>Some\(\"[0-9a-f]+\"\)|None) "
    r"budget_peak=(?P<budget_peak>\d+) budget_used=(?P<budget_used>\d+) "
    r"spill_partitions=(?P<spill_partitions>\d+) spill_bytes=(?P<spill_bytes>\d+) "
    r"cpu_wait_delta=\((?P<wait_count>\d+), (?P<wait_ns>\d+)\) "
    r"spill_root_empty=(?P<root_empty>true|false)$",
    re.MULTILINE,
)
CANCEL_RE = re.compile(
    r"^C08_CANCEL label=(?P<label>\S+) entered_ns=(?P<entered>\d+) "
    r"cancelled_ns=(?P<cancelled>\d+) finished_ns=(?P<finished>\d+) "
    r"error_code=(?P<error>\d+) budget_used=(?P<budget>\d+) "
    r"spill_used_after=(?P<spill>\d+) root_empty=(?P<root_empty>true|false)$",
    re.MULTILINE,
)
BUDGET_RE = re.compile(
    r"^C08_BUDGET label=(?P<label>\S+) entered_ns=(?P<entered>\d+) "
    r"finished_ns=(?P<finished>\d+) error_code=(?P<error>\d+) "
    r"used_before_release=(?P<before>\d+) used_after_release=(?P<after>\d+) "
    r"spill_used_after=(?P<spill>\d+) root_empty=(?P<root_empty>true|false)$",
    re.MULTILINE,
)
BOUNDARY_RE = re.compile(
    r"^C08_BOUNDARY label=(?P<label>\S+) input_scan_workers_used=(?P<input>\d+) "
    r"hash_join_body=(?P<body>\S+) build=(?P<build>\S+) probe=(?P<probe>\S+) "
    r"runtime_filter=(?P<runtime>\S+) result_merge=(?P<merge>\S+) spill=(?P<spill>\S+)$",
    re.MULTILINE,
)
SORT_FAILURE_RE = re.compile(
    r"^C08_SORT_FAILURE error_code=(?P<error>\d+) budget_used=(?P<budget>\d+) "
    r"spill_used_after=(?P<spill>\d+) root_empty=(?P<root_empty>true|false)$",
    re.MULTILINE,
)
FAULT_BUDGET_RE = re.compile(
    r"^C08_FAULT budget_insufficient code=(?P<error>\d+) parent_used=(?P<budget>\d+) "
    r"spill_used_after=(?P<spill>\d+) root_empty=(?P<root_empty>true|false)$",
    re.MULTILINE,
)
FAULT_CANCEL_RE = re.compile(
    r"^C08_FAULT cancelled code=(?P<error>\d+) reexecute=begin "
    r"budget_used=(?P<budget>\d+) spill_used_after=(?P<spill>\d+) "
    r"root_empty=(?P<root_empty>true|false)$",
    re.MULTILINE,
)
RSS_RE = re.compile(r"RSS_SAMPLE pid=\d+ peak_vm_hwm_kib=(\d+)")


def fail(message):
    raise RuntimeError(message)


def percentile(values, fraction):
    values = sorted(values)
    rank = (len(values) - 1) * fraction
    lower = int(rank)
    upper = min(lower + 1, len(values) - 1)
    return values[lower] + (values[upper] - values[lower]) * (rank - lower)


def percentile_text(values, divisor=1):
    return "/".join(
        f"{value / divisor:.2f}"
        for value in (percentile(values, 0.50), percentile(values, 0.95), percentile(values, 0.99))
    )


def set_text(values):
    return "{" + ",".join(str(value) for value in sorted(set(values), key=str)) + "}"


def parse_tuple(value):
    return tuple(int(part.strip()) for part in value[1:-1].split(","))


def parse_order(value):
    if not value.strip():
        return []
    return [int(part.strip()) for part in value.split(",")]


def optional_integer(value):
    if value == "None":
        return None
    return int(re.search(r"\d+", value).group())


def optional_hash(value):
    if value == "None":
        return None
    return value[6:-2]


def read_runs(root, prefix):
    runs = []
    for config in CONFIGS:
        for repeat in REPEATS:
            stem = f"{prefix}-{config}-r{repeat}"
            log = root / f"{stem}.log"
            exit_file = root / f"{stem}.exit"
            if not log.is_file() or not exit_file.is_file():
                fail(f"missing {stem}.log or {stem}.exit")
            exit_text = exit_file.read_text().strip()
            if exit_text != "0":
                fail(f"{stem} exited with {exit_text}")
            runs.append((config, repeat, log, log.read_text()))
    return runs


def strict_records(pattern, text, source, name, prefix):
    records = []
    for line in text.splitlines():
        candidate = line
        if (
            prefix in {"C08_FIXTURE", "C08_FAIRNESS"}
            and line.startswith("test ")
            and f" {prefix} " in line
        ):
            candidate = line[line.index(prefix) :]
        if not candidate.startswith(prefix + " "):
            continue
        match = pattern.fullmatch(candidate)
        if match is None:
            fail(f"{source}: malformed {name} record: {candidate}")
        records.append(match.groupdict())
    return records


def parse_metrics(text, source):
    metrics = strict_records(METRIC_RE, text, source, "C08_METRIC", "C08_METRIC")
    by_label = defaultdict(list)
    for metric in metrics:
        for key in (
            "effective", "wall", "rows", "workers", "max_active", "active", "budget_peak",
            "budget_used", "spill_partitions", "spill_bytes", "runtime_filters", "rf_pruned_rows",
            "subquery_builds", "dependent_plans", "subquery_probes", "batch_exists_rows", "batch_mark_rows",
        ):
            metric[key] = int(metric[key])
        metric["cache"] = parse_tuple(metric["cache"])
        metric["wait"] = parse_tuple(metric["wait"])
        by_label[metric["label"]].append(metric)
    if set(by_label) != METRIC_LABELS:
        fail(f"{source}: metric labels are {sorted(by_label)}")
    if any(len(values) != 1 for values in by_label.values()):
        fail(f"{source}: duplicate metric label")
    return {label: values[0] for label, values in by_label.items()}


def parse_results(text, source):
    results = defaultdict(list)
    for result in strict_records(RESULT_RE, text, source, "C08_RESULT", "C08_RESULT"):
        result["rows"] = int(result["rows"])
        results[result["label"]].append(result)
    if set(results) != RESULT_LABELS:
        fail(f"{source}: result labels are {sorted(results)}")
    for label, values in results.items():
        if len(values) != 1:
            fail(f"{source}: duplicate C08_RESULT label {label}")
    return results


def parse_resources(text, source):
    resources = defaultdict(list)
    for resource in strict_records(RESOURCE_RE, text, source, "C08_RESOURCE", "C08_RESOURCE"):
        resource["spill"] = int(resource["spill"])
        resources[resource["label"]].append(resource)
    if set(resources) != METRIC_LABELS:
        fail(f"{source}: resource labels are {sorted(resources)}")
    if any(len(values) != 1 for values in resources.values()):
        fail(f"{source}: duplicate resource label")
    return {label: values[0] for label, values in resources.items()}


def parse_one(pattern, text, source, name):
    matches = strict_records(pattern, text, source, name, name)
    if len(matches) != 1:
        fail(f"{source}: expected one {name}, got {len(matches)}")
    return matches[0]


def parse_records(pattern, text, source, name, labels):
    records = defaultdict(list)
    for record in strict_records(pattern, text, source, name, name):
        records[record["label"]].append(record)
    if set(records) != labels:
        fail(f"{source}: {name} labels are {sorted(records)}")
    if any(len(values) != 1 for values in records.values()):
        fail(f"{source}: duplicate {name} record")
    return {label: values[0] for label, values in records.items()}


def parse_single(pattern, text, source, name):
    prefix = name
    matches = strict_records(pattern, text, source, name, prefix)
    if len(matches) != 1:
        fail(f"{source}: expected one {name}, got {len(matches)}")
    return matches[0]


def expected_effective(available, requested_limit):
    return max(1, min(available, requested_limit))


def validate_worker_contract(metrics, fixture, worker_asserts, source, config):
    expected_requested = "unset" if config == "default" else config
    requested_limit = REQUESTED_LIMITS[config]
    requested = fixture["requested"]
    available = int(fixture["available"])
    effective = int(fixture["effective"])
    cold_blocks = int(fixture["cold_blocks"])
    sort_blocks = int(fixture["sort_blocks"])
    expected = expected_effective(available, requested_limit)
    if requested != expected_requested:
        fail(f"{source}: fixture requested worker limit does not match {config} filename")
    if available < 1 or effective != expected:
        fail(f"{source}: fixture effective workers do not match host and {config} limit")
    if cold_blocks < 2 or sort_blocks < 2:
        fail(f"{source}: invalid fixture worker/block counts")
    for metric in metrics.values():
        if metric["requested"] != expected_requested:
            fail(f"{source}: {metric['label']} requested worker limit does not match {config} filename")
        if metric["effective"] != expected:
            fail(f"{source}: {metric['label']} effective worker limit differs from fixture")
        if metric["active"] != 0 or metric["budget_used"] != 0:
            fail(f"{source}: {metric['label']} retained active permit or Budget")
    if set(worker_asserts) != PARALLEL_INPUT_LABELS:
        fail(f"{source}: worker assertions are {sorted(worker_asserts)}")
    for label, record in worker_asserts.items():
        expected_blocks = cold_blocks if label == "cold_scan_aggregate" else sort_blocks
        if record["requested"] != expected_requested:
            fail(f"{source}: {label} worker assertion requested limit does not match {config} filename")
        if int(record["available"]) != available:
            fail(f"{source}: {label} worker assertion host count differs from fixture")
        if int(record["effective"]) != expected or int(record["blocks"]) != expected_blocks:
            fail(f"{source}: {label} worker assertion does not match fixture")
        workers = int(record["workers"])
        if workers != metrics[label]["workers"]:
            fail(f"{source}: {label} worker assertion disagrees with metric")
        if effective == 1:
            if workers != 0:
                fail(f"{source}: {label} did not use the one-worker fallback")
        elif workers < 2 or workers > min(expected, expected_blocks):
            fail(f"{source}: {label} did not hit multiple valid lanes")
    for label in HASH_JOIN_LABELS:
        metric = metrics[label]
        if metric["workers"] != 0 or metric["max_active"] < 1:
            fail(f"{source}: {label} Hash Join producer boundary changed")
    for label in CORRELATED_LABELS:
        metric = metrics[label]
        if metric["workers"] != 0:
            fail(f"{source}: {label} unexpectedly used worker lanes")
        if metric["subquery_builds"] < 1 or metric["dependent_plans"] < 1 or metric["subquery_probes"] < 1:
            fail(f"{source}: {label} lost run_nested candidate/probe evidence")
    if metrics["correlated_exists"]["batch_exists_rows"] < 1:
        fail(f"{source}: correlated EXISTS lost batch probe evidence")
    if metrics["correlated_in"]["batch_mark_rows"] < 1:
        fail(f"{source}: correlated IN lost batch probe evidence")


def validate_scenario(text, source, config):
    metrics = parse_metrics(text, source)
    results = parse_results(text, source)
    resources = parse_resources(text, source)
    fixture = parse_one(FIXTURE_RE, text, source, "C08_FIXTURE")
    worker_asserts = defaultdict(list)
    for record in strict_records(
        WORKER_ASSERT_RE, text, source, "C08_WORKER_ASSERT", "C08_WORKER_ASSERT"
    ):
        worker_asserts[record["label"]].append(record)
    if any(len(values) != 1 for values in worker_asserts.values()):
        fail(f"{source}: duplicate worker assertion")
    worker_asserts = {label: values[0] for label, values in worker_asserts.items()}
    validate_worker_contract(metrics, fixture, worker_asserts, source, config)
    for result_label, values in results.items():
        metric_label = result_label if result_label in METRIC_LABELS else RERUN_TO_METRIC[result_label]
        result = values[0]
        metric = metrics[metric_label]
        if result["rows"] != metric["rows"]:
            fail(f"{source}: {result_label} result rows differ from {metric_label} metric rows")
        if result["hash"] != metric["hash"]:
            fail(f"{source}: {result_label} metric/result hash differs")
        if result["columns"] != results[metric_label][0]["columns"]:
            fail(f"{source}: {result_label} columns hash differs from {metric_label}")
        if result["schema"] != results[metric_label][0]["schema"]:
            fail(f"{source}: {result_label} schema hash differs from {metric_label}")
    for label in METRIC_LABELS:
        if resources[label]["spill"] != 0:
            fail(f"{source}: {label} retained spill reservation")
    cancel_records = parse_records(CANCEL_RE, text, source, "C08_CANCEL", CANCEL_LABELS)
    for label, record in cancel_records.items():
        entered = int(record["entered"])
        cancelled = int(record["cancelled"])
        finished = int(record["finished"])
        if not entered <= cancelled <= finished:
            fail(f"{source}: {label} cancellation timestamps are invalid")
        if (
            int(record["error"]) != 1317
            or int(record["budget"]) != 0
            or int(record["spill"]) != 0
            or record["root_empty"] != "true"
        ):
            fail(f"{source}: {label} cancellation resources or error are invalid")
    budget_records = parse_records(BUDGET_RE, text, source, "C08_BUDGET", BUDGET_LABELS)
    for label, record in budget_records.items():
        if int(record["entered"]) > int(record["finished"]):
            fail(f"{source}: {label} budget timestamps are invalid")
        if (
            int(record["error"]) != 1037
            or int(record["before"]) < 1
            or int(record["after"]) != 0
            or int(record["spill"]) != 0
            or record["root_empty"] != "true"
        ):
            fail(f"{source}: {label} budget release evidence is invalid")
    boundaries = parse_records(BOUNDARY_RE, text, source, "C08_BOUNDARY", BOUNDARY_LABELS)
    for label, record in boundaries.items():
        if (
            int(record["input"]) != 0
            or record["body"] != "producer_serial"
            or record["build"] != "producer"
            or record["probe"] != "producer"
            or record["runtime"] != "producer"
            or record["merge"] != "producer"
            or record["spill"] != "producer"
        ):
            fail(f"{source}: {label} producer boundary evidence is invalid")
    fault_prefixes = (
        "C08_FAULT budget_insufficient ",
        "C08_FAULT cancelled ",
    )
    for line in text.splitlines():
        if line.startswith("C08_FAULT ") and not line.startswith(fault_prefixes):
            fail(f"{source}: unknown C08_FAULT record: {line}")
    sort_failure = parse_single(SORT_FAILURE_RE, text, source, "C08_SORT_FAILURE")
    if (
        int(sort_failure["error"]) != 1037
        or int(sort_failure["budget"]) != 0
        or int(sort_failure["spill"]) != 0
        or sort_failure["root_empty"] != "true"
    ):
        fail(f"{source}: invalid C08_SORT_FAILURE resources")
    fault_budget = parse_single(FAULT_BUDGET_RE, text, source, "C08_FAULT budget_insufficient")
    if int(fault_budget["error"]) != 1037 or int(fault_budget["budget"]) != 0 or int(fault_budget["spill"]) != 0 or fault_budget["root_empty"] != "true":
        fail(f"{source}: invalid budget fault evidence")
    fault_cancel = parse_single(FAULT_CANCEL_RE, text, source, "C08_FAULT cancelled")
    if int(fault_cancel["error"]) != 1317 or int(fault_cancel["budget"]) != 0 or int(fault_cancel["spill"]) != 0 or fault_cancel["root_empty"] != "true":
        fail(f"{source}: invalid cancellation fault evidence")
    rss = RSS_RE.findall(text)
    if len(rss) != 1:
        fail(f"{source}: expected one RSS_SAMPLE, got {len(rss)}")
    return metrics, results, int(rss[0])


def validate_fairness(text, source, config):
    fairness = {}
    expected_requested = "unset" if config == "default" else config
    requested_limit = REQUESTED_LIMITS[config]
    for record in strict_records(FAIRNESS_RE, text, source, "C08_FAIRNESS", "C08_FAIRNESS"):
        concurrency = int(record["concurrency"])
        if concurrency in fairness:
            fail(f"{source}: duplicate fairness summary for {concurrency}")
        record["concurrency"] = concurrency
        available = int(record["available"])
        effective = int(record["effective"])
        if record["config"] != config or record["requested"] != expected_requested:
            fail(f"{source}: fairness requested worker limit does not match {config} filename")
        if available < 1 or effective != expected_effective(available, requested_limit):
            fail(f"{source}: fairness effective workers do not match host and {config} limit")
        record["effective"] = int(record["effective"])
        record["available"] = available
        record["blocks"] = int(record["blocks"])
        record["active"] = int(record["active"])
        record["barrier"] = record["barrier"] == "true"
        record["launch_order"] = parse_order(record["launch_order"])
        record["entered_order"] = parse_order(record["entered_order"])
        record["single_query_ms"] = float(record["single_query_ms"])
        record["deadline_ms"] = float(record["deadline_ms"])
        record["index0_entered"] = int(record["index0_entered"])
        record["index0_cancelled"] = int(record["index0_cancelled"])
        record["index0_finished"] = int(record["index0_finished"])
        if record["blocks"] < 2:
            fail(f"{source}: fairness fixture has fewer than two blocks")
        expected_indexes = list(range(concurrency))
        if not record["barrier"] or record["policy"] != "simultaneous":
            fail(f"{source}: fairness launch barrier is not simultaneous")
        if sorted(record["launch_order"]) != expected_indexes:
            fail(f"{source}: fairness launch order is incomplete or duplicated")
        if sorted(record["entered_order"]) != expected_indexes:
            fail(f"{source}: fairness entered order is incomplete or duplicated")
        if record["index0_cancelled"] < record["index0_entered"]:
            fail(f"{source}: fairness index 0 summary cancellation precedes entry")
        if record["deadline_ms"] <= 0 or record["single_query_ms"] <= 0:
            fail(f"{source}: fairness deadline evidence is invalid")
        fairness[concurrency] = record
    if set(fairness) != {2, 4}:
        fail(f"{source}: fairness concurrency values are {sorted(fairness)}")
    if any(record["active"] != 0 for record in fairness.values()):
        fail(f"{source}: fairness retained active CPU permits")

    records = defaultdict(list)
    for record in strict_records(
        FAIR_QUERY_RE, text, source, "C08_FAIR_QUERY", "C08_FAIR_QUERY"
    ):
        for key in (
            "concurrency", "index", "launch_seq", "launch_ns", "entered_seq", "entered", "finished", "budget_peak", "budget_used",
            "spill_partitions", "spill_bytes", "wait_count", "wait_ns",
        ):
            record[key] = int(record[key])
        record["cancelled"] = optional_integer(record["cancelled"])
        record["rows"] = optional_integer(record["rows"])
        record["error"] = optional_integer(record["error"])
        record["hash"] = optional_hash(record["hash"])
        record["root_empty"] = record["root_empty"] == "true"
        record["available"] = int(record["available"])
        record["effective"] = int(record["effective"])
        expected_requested = "unset" if config == "default" else config
        if record["config"] != config or record["requested"] != expected_requested:
            fail(f"{source}: fairness query configuration does not match {config} filename")
        summary = fairness.get(record["concurrency"])
        if summary is None:
            fail(f"{source}: fairness query has no matching summary")
        if (
            record["available"] != summary["available"]
            or record["effective"] != summary["effective"]
            or record["requested"] != summary["requested"]
        ):
            fail(f"{source}: fairness query configuration differs from summary")
        records[record["concurrency"]].append(record)
    if set(records) != {2, 4}:
        fail(f"{source}: fairness query concurrency values are {sorted(records)}")
    for concurrency, values in records.items():
        if len(values) != concurrency:
            fail(f"{source}: fairness query count for {concurrency} is {len(values)}")
        if {record["index"] for record in values} != set(range(concurrency)):
            fail(f"{source}: fairness indexes are incomplete for {concurrency}")
        expected_indexes = list(range(concurrency))
        launch_sequences = sorted(record["launch_seq"] for record in values)
        entered_sequences = sorted(record["entered_seq"] for record in values)
        if launch_sequences != expected_indexes:
            fail(f"{source}: launch sequences are incomplete or duplicated for {concurrency}")
        if entered_sequences != expected_indexes:
            fail(f"{source}: entered sequences are incomplete or duplicated for {concurrency}")
        summary = fairness[concurrency]
        launch_order = [record["index"] for record in sorted(values, key=lambda item: item["launch_seq"])]
        entered_order = [record["index"] for record in sorted(values, key=lambda item: item["entered_seq"])]
        if launch_order != summary["launch_order"]:
            fail(f"{source}: summary launch order differs from query launch sequences")
        if entered_order != summary["entered_order"]:
            fail(f"{source}: summary entered order differs from query entered sequences")
        index_zero = next(record for record in values if record["index"] == 0)
        if (
            summary["index0_entered"] != index_zero["entered"]
            or summary["index0_cancelled"] != index_zero["cancelled"]
            or summary["index0_finished"] != index_zero["finished"]
        ):
            fail(f"{source}: index 0 summary timestamps differ from query record")
        for record in values:
            if not record["launch_ns"] <= record["entered"] <= record["finished"]:
                fail(f"{source}: query launch/entered/finished timestamps are invalid")
            if record["budget_used"] != 0 or not record["root_empty"]:
                fail(f"{source}: query resources were not returned")
            if record["index"] == 0:
                if record["cancelled"] is None or record["error"] != 1317 or record["rows"] is not None:
                    fail(f"{source}: cancelled query record is invalid")
                if record["cancelled"] < record["entered"] or record["finished"] < record["cancelled"]:
                    fail(f"{source}: cancelled query timestamps are invalid")
            elif record["error"] is not None or record["rows"] != 20000:
                fail(f"{source}: non-cancelled query did not return 20000 rows")
    return records


def summarize_scenarios(runs):
    grouped = defaultdict(list)
    for config, repeat, log, text in runs:
        metrics, results, rss = validate_scenario(text, log.name, config)
        for label, metric in metrics.items():
            grouped[(config, label)].append((metric, results[label][0], rss))
    print(
        "config\tlabel\tn\twall_p50_ms\twall_p95_ms\twall_p99_ms\trows\tresult_hashes\t"
        "columns_hashes\tschema_hashes\tworkers_used\tmax_active_permits\tactive_after\t"
        "rss_p50_kib/rss_p95_kib/rss_p99_kib\tbudget_peak_p50_kib/p95/p99\tbudget_used\t"
        "spill_partitions\tspill_bytes\truntime_filters\tobject_cache_delta\t"
        "cpu_wait_count_p50/p95/p99\tcpu_wait_ns_p50/p95/p99"
    )
    for (config, label), entries in sorted(grouped.items()):
        if len(entries) != 5:
            fail(f"{config}/{label}: expected five repeats, got {len(entries)}")
        metrics = [entry[0] for entry in entries]
        results = [entry[1] for entry in entries]
        hashes = {result["hash"] for result in results}
        columns = {result["columns"] for result in results}
        schemas = {result["schema"] for result in results}
        if len(hashes) != 1 or len(columns) != 1 or len(schemas) != 1:
            fail(f"{config}/{label}: repeated result or metadata hashes differ")
        print(
            "\t".join(
                (
                    config, label, str(len(entries)),
                    percentile_text([metric["wall"] for metric in metrics], 1_000_000),
                    str(metrics[0]["rows"]), next(iter(hashes)), next(iter(columns)), next(iter(schemas)),
                    set_text(metric["workers"] for metric in metrics),
                    set_text(metric["max_active"] for metric in metrics),
                    set_text(metric["active"] for metric in metrics),
                    percentile_text([entry[2] for entry in entries]),
                    percentile_text([metric["budget_peak"] for metric in metrics], 1024),
                    set_text(metric["budget_used"] for metric in metrics),
                    set_text(metric["spill_partitions"] for metric in metrics),
                    set_text(metric["spill_bytes"] for metric in metrics),
                    set_text(metric["runtime_filters"] for metric in metrics),
                    set_text(metric["cache"] for metric in metrics),
                    percentile_text([metric["wait"][0] for metric in metrics]),
                    percentile_text([metric["wait"][1] for metric in metrics]),
                )
            )
        )


def summarize_fairness(runs):
    grouped = defaultdict(list)
    for config, repeat, log, text in runs:
        records = validate_fairness(text, log.name, config)
        for concurrency, values in records.items():
            grouped[(config, concurrency)].extend(values)
    print("\nFAIRNESS")
    print(
        "config\tconcurrency\tqueries\tentered_p50/p95/p99_ms\tfinished_p50/p95/p99_ms\t"
        "budget_peak_p50/p95/p99_kib\tbudget_used\tspill_partitions\tspill_bytes\t"
        "wait_count_p50/p95/p99\twait_ns_p50/p95/p99\tresult_hashes\tspill_root_empty"
    )
    for (config, concurrency), records in sorted(grouped.items()):
        if len(records) != 5 * concurrency:
            fail(f"{config}/{concurrency}: expected {5 * concurrency} fairness records, got {len(records)}")
        hashes = {record["hash"] for record in records if record["hash"] is not None}
        if len(hashes) != 1:
            fail(f"{config}/{concurrency}: fairness result hashes differ")
        print(
            "\t".join(
                (
                    config, str(concurrency), str(len(records)),
                    percentile_text([record["entered"] for record in records], 1_000_000),
                    percentile_text([record["finished"] for record in records], 1_000_000),
                    percentile_text([record["budget_peak"] for record in records], 1024),
                    set_text(record["budget_used"] for record in records),
                    set_text(record["spill_partitions"] for record in records),
                    set_text(record["spill_bytes"] for record in records),
                    percentile_text([record["wait_count"] for record in records]),
                    percentile_text([record["wait_ns"] for record in records]),
                    set_text(hashes), set_text(record["root_empty"] for record in records),
                )
            )
        )


def reject_unexpected_root_files(root):
    expected = re.compile(r"(?:scenarios|fairness)-(?:default|1|2|4)-r[1-5]\.(?:log|exit)")
    for prefix in ("scenarios", "fairness"):
        for path in root.glob(f"{prefix}-*"):
            if path.is_file() and not expected.fullmatch(path.name):
                fail(f"{root}: unexpected formal-root file {path.name}")


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, default=Path("target/c08-multilane-audit"))
    args = parser.parse_args(argv)
    root = args.root
    try:
        reject_unexpected_root_files(root)
        scenarios = read_runs(root, "scenarios")
        fairness = read_runs(root, "fairness")
        summarize_scenarios(scenarios)
        summarize_fairness(fairness)
    except (OSError, RuntimeError, ValueError, AttributeError) as error:
        print(f"summarize.py: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
