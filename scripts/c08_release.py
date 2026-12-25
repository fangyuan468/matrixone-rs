"""Run with an isolated Linux --release kernel test binary."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

if __package__:
    from .c08_multilane_summarize import percentile
else:
    from c08_multilane_summarize import percentile

CASES = "scan join join_disk sort sort_disk page exists in scalar".split()
SORT_CASES = ("sort_control", "sort", "sort_disk", "page")
PHASES = {
    "sort_control": set(),
    "sort": {"prepare", "compare", "select"},
    "sort_disk": {"prepare", "compare", "write", "merge"},
    "page": {"topn", "select"},
}
LAYOUTS = ("hot-heavy", "cold-heavy")
WORKERS = (1, 2, 4, 8)


def check(ok, context):
    if not ok:
        raise ValueError(context)


def sample(binary, root, db, case, w, rep, copy_ns=0, phases=False, layout=None, config=None):
    path = root / f"{case}-{w}-{rep}"
    env = dict(os.environ, C08_DB=str(db), C08_CASE=case, MORS_PARALLEL_WORKERS=str(w))
    for key, value in zip(("C08_SIZE", "C08_WIDTH", "C08_THRESHOLD"), config or (None,)*3):
        if value is None:
            env.pop(key, None)
        else:
            env[key] = str(value)
    env.pop("C08_LAYOUT", None)
    if layout:
        env["C08_LAYOUT"] = layout
    if phases:
        env["C08_PHASES"] = "1"
    else:
        env.pop("C08_PHASES", None)
    cmd = [binary, "--ignored", "--exact",
           "c08_multilane_audit_tests::c08_release_sample", "--nocapture"]
    with path.with_suffix(".stdout").open("xb") as out, path.with_suffix(".stderr").open("xb") as err:
        start = time.time_ns()
        result = subprocess.run(cmd, stdout=out, stderr=err, env=env)
        end = time.time_ns()
    path.with_suffix(".exit").write_text(str(result.returncode)+"\n")
    result.check_returncode()
    lines = path.with_suffix(".stdout").read_text().splitlines()

    def field(key):
        prefix = "C08_" + key + " "
        value, = [line.split(prefix, 1)[1] for line in lines if prefix in line]
        return value

    entered, opened = map(int, field("START").split())
    d = dict(case=case, requested=w, rep=rep, startup_ns=entered-start,
             copy_ns=copy_ns, open_ns=opened, process_ns=end-start, exit=result.returncode)
    if config:
        check(tuple(map(int, field("CONFIG").split())) == config, path)
        d.update(size=config[0], width=config[1], threshold=config[2])
    if case != "fixture":
        d.update(json.loads(field("DATA")))
        d.update(json.loads(field("END")))
        if layout:
            d.update(json.loads(field("LAYOUT")))
            check(d["layout"] == layout, path)
            if not phases:
                d["multiset"] = field("BAG")
        if phases:
            d.update(json.loads(field("PHASES")))
        d.update(item.split("=") for item in field("RESULT").split())
        if case in ("sort", "sort_disk", "page"):
            d["page"] = field("PAGE")
        metric = dict(re.findall(r"(\w+)=(\w+)", field("METRIC")))
        check(metric["requested_workers"] == str(w) and metric["wall_ns"] == str(d["wall_ns"]), path)
        if layout:
            d.update(workers_used=int(metric["workers_used"]), effective_workers=int(metric["effective_workers"]))
    path.with_suffix(".json").write_text(json.dumps(d)+"\n")
    return d


def binary_hash(binary):
    # A large parent RSS at fork can dominate child getrusage after exec.
    digest = hashlib.sha256()
    with binary.open("rb") as source:
        for block in iter(lambda: source.read(65536), b""):
            digest.update(block)
    return digest.hexdigest()


def run(binary, root, smoke, phases):
    root.mkdir()
    digest = binary_hash(binary)
    (root / "binary.sha256").write_text(digest+"\n")
    with tempfile.TemporaryDirectory() as tmp:
        fixture = Path(tmp) / "fixture"
        sample(binary, root, fixture, "fixture", 1, 0)
        expected = {}
        for rep in range(1 if smoke else 12):
            for c in SORT_CASES if phases else CASES:
                for w in WORKERS[rep % 4:] + WORKERS[:rep % 4]:
                    db = Path(tmp) / "sample"
                    start = time.monotonic_ns()
                    shutil.copytree(fixture, db)
                    copy_ns = time.monotonic_ns() - start
                    d = sample(binary, root, db, c, w, rep, copy_ns, phases)
                    shutil.rmtree(db)
                    print(c, w, rep, d["wall_ns"], flush=True)
                    if smoke and phases:
                        validate(d, expected, phases=True)
    check(binary_hash(binary) == digest, binary)


def run_layouts(binary, root, smoke):
    digest = binary_hash(binary)
    expected = {}
    root.mkdir(exist_ok=True)
    (root / "binary.sha256").write_text(digest+"\n")
    with tempfile.TemporaryDirectory() as tmp:
        for layout in LAYOUTS:
            dest = root / layout
            dest.mkdir()
            (dest / "off").mkdir()
            sample(binary, dest, Path(tmp) / layout, "fixture", 1, 0, layout=layout)
        for rep in range(1 if smoke else 12):
            for case in SORT_CASES:
                for w in WORKERS[rep % 4:] + WORKERS[:rep % 4]:
                    for layout in LAYOUTS[::1 if rep % 2 else -1]:
                        dest = root / layout
                        sides = [True] if w != 1 else [rep % 2 == 0, rep % 2 != 0]
                        for on in sides:
                            db = Path(tmp) / "sample"
                            start = time.monotonic_ns()
                            shutil.copytree(Path(tmp) / layout, db)
                            elapsed = time.monotonic_ns() - start
                            d = sample(binary, dest if on else dest / "off", db, case, w, rep,
                                       elapsed, on, layout)
                            shutil.rmtree(db)
                            validate(d, expected, phases=on)
                            print(layout, case, w, rep, on, d["wall_ns"], flush=True)
    check(binary_hash(binary) == digest, binary)


# Vary one input dimension at a time around the C-08.2c fixture.
SHAPES = ((100000, 0), (25000, 0), (400000, 0), (100000, 16), (100000, 64))


def trials(size, width):
    workers = WORKERS if (size, width) == SHAPES[0] else (1, 8)
    yield "control", "sort_control", 0, workers
    yield "memory", "sort", 128 * 1024**2, workers
    yield "few", "sort_disk", size * 32, workers
    yield "many", "sort_disk", 256 * 1024, workers
    yield "page", "page", 0, workers


def validate_sensitive(d, expected, config, layout, case, w, rep, on):
    check((d["size"], d["width"], d["threshold"]) == config, d)
    check((d["layout"], d["case"], d["requested"], d["rep"]) == (layout, case, w, rep), d)
    check(("phases" in d) == on and d["budget_peak"] > 0, d)
    check(d["input_batches"] == d["hot_morsels"] + d["cold_morsels"], d)
    check(d["output_batches"] > 0, d)
    if case == "sort_control":
        check(d["output_batches"] == d["input_batches"], d)
    elif on:
        check(d["output_batches"] == d["phases"]["reply"][2], d)
    counts = tuple(d[k] for k in ("hot_rows", "cold_rows", "cold_blocks", "cold_morsels"))
    check(expected.setdefault(layout, counts) == counts, d)
    validate(d, expected, phases=on)
    if case == "sort_disk":
        if on:
            check(d["phases"]["compare"][2] == d["partitions"], d)
        key = f"runs-{layout}-{w}"
        few, many = expected.get(key, (0, float("inf")))
        if config[2] == 256 * 1024:
            many = min(many, d["partitions"])
        else:
            few = max(few, d["partitions"])
        check(few < many, d)
        expected[key] = few, many


def run_sensitive(binary, root, smoke):
    digest = binary_hash(binary)
    root.mkdir()
    (root / "binary.sha256").write_text(digest+"\n")
    for size, width in SHAPES:
        expected = {}
        base = root / f"{size}-{width}"
        with tempfile.TemporaryDirectory() as tmp:
            for layout in LAYOUTS:
                dest = base / layout
                dest.mkdir(parents=True)
                sample(binary, dest, Path(tmp)/layout, "fixture", 1, 0,
                       layout=layout, config=(size, width, 0))
            for rep in range(1 if smoke else 12):
                for name, case, threshold, workers in trials(size, width):
                    config = size, width, threshold
                    offset = rep % len(workers)
                    for w in workers[offset:] + workers[:offset]:
                        for layout in LAYOUTS[::1 if rep % 2 else -1]:
                            for on in ([rep % 2 == 0, rep % 2 != 0] if w == 1 else [True]):
                                dest = base / layout / name / ("on" if on else "off")
                                dest.mkdir(parents=True, exist_ok=True)
                                db = Path(tmp) / "sample"
                                start = time.monotonic_ns()
                                shutil.copytree(Path(tmp)/layout, db)
                                elapsed = time.monotonic_ns() - start
                                d = sample(binary, dest, db, case, w, rep, elapsed, on, layout, config)
                                shutil.rmtree(db)
                                validate_sensitive(d, expected, config, layout, case, w, rep, on)
                                print(size, width, layout, name, w, rep, on, d["wall_ns"], flush=True)
    check(binary_hash(binary) == digest, binary)


def summarize_sensitive(root):
    digest = (root / "binary.sha256").read_text().strip()
    check(re.fullmatch("[a-f0-9]{64}", digest), root)
    bench = ["# C-08.2d Release", "", f"SHA-256 {digest}", "",
             "2 warm-ups excluded, n=10. Times in ms, medians unless marked. "
             "Page cache uncontrolled. CPU self includes all threads.", "",
             "|size/key/layout/trial|w|hot/cold rows|blocks|hot/cold morsels|in/out batches|used/effective|"
             "copy/start/open|wall p50/p95|producer/self|Budget peak B|runs/bytes|spill/active after|",
             "|---|" + "---:|" * 12]
    phases = ["# Producer medians", "",
              "Hot/cold include est children sampled every 256/5 calls from call one. "
              "Do not add estimates to parents. Calls include unsampled callbacks. "
              "Hashes and empty interval outside SQL.", "",
              "|shape|w|phase|wall ms|thread CPU ms|% producer CPU|calls|",
              "|---|---:|---|---:|---:|---:|---:|"]
    calibration = []
    for size, width in SHAPES:
        expected = {}
        for layout in LAYOUTS:
            for name, case, threshold, workers in trials(size, width):
                tag = f"{size}-{width}/{layout}/{name}"
                for w in workers:
                    rows, deltas, untimed = [], [], []
                    for rep in range(12):
                        for on in ([False, True] if w == 1 else [True]):
                            path = root / tag / ("on" if on else "off") / f"{case}-{w}-{rep}"
                            d = json.loads(path.with_suffix(".json").read_text())
                            check(int(path.with_suffix(".exit").read_text()) == 0, path)
                            validate_sensitive(d, expected, (size, width, threshold),
                                               layout, case, w, rep, on)
                            if not on:
                                off = d
                            elif rep >= 2:
                                rows.append(d)
                                if w == 1:
                                    untimed.append(off["wall_ns"]/1e6)
                                    deltas.append((d["wall_ns"] - off["wall_ns"])/1e6)

                    def span(key):
                        values = [r[key] for r in rows]
                        lo, hi = min(values), max(values)
                        return str(lo) if lo == hi else f"{lo}–{hi}"

                    def median(key, scale=1e6, fraction=.5):
                        return percentile([r[key]/scale for r in rows], fraction)

                    if deltas:
                        calibration.append(f"{tag} w=1 n=10 off_ms={percentile(untimed,.5):.3f} "
                                           f"on_ms={median('wall_ns'):.3f} paired_delta_ms={percentile(deltas,.5):.3f} "
                                           f"empty_ns={percentile([r['empty_hook'][0]/10000 for r in rows],.5):.1f}")
                    phases.extend(phase_rows(tag, w, rows))
                    cpu = percentile([(r["user_us"]+r["sys_us"])/1000 for r in rows], .5)
                    bench.append(f"|{tag}|{w}|{span('hot_rows')}/{span('cold_rows')}|{span('cold_blocks')}|"
                                 f"{span('hot_morsels')}/{span('cold_morsels')}|"
                                 f"{span('input_batches')}/{span('output_batches')}|"
                                 f"{span('workers_used')}/{span('effective_workers')}|"
                                 f"{median('copy_ns'):.3f}/{median('startup_ns'):.3f}/{median('open_ns'):.3f}|"
                                 f"{median('wall_ns'):.3f}/{median('wall_ns',fraction=.95):.3f}|"
                                 f"{median('producer_us',1000):.3f}/{cpu:.3f}|{span('budget_peak')}|"
                                 f"{span('partitions')}/{span('bytes')}|{span('spill')}/{span('active')}|")
    for name, lines in (("benchmark-summary.md", bench), ("phase-summary.md", phases),
                        ("calibration-summary.log", calibration)):
        (root.parent / name).write_text("\n".join(lines)+"\n")


def validate_sort_cleanup(log):
    for prefix, code in (("C08_CANCEL label=order_by_cancel ", "1317"),
                         ("C08_SORT_FAILURE ", "1037")):
        line, = [line for line in log.splitlines() if line.startswith(prefix)]
        fields = dict(re.findall(r"(\w+)=(\w+)", line))
        check(fields.get("error_code") == code and fields.get("budget_used") == "0"
              and fields.get("spill_used_after") == "0" and fields.get("root_empty") == "true", line)


def validate_layout(d):
    check(d["layout"] in LAYOUTS, d)
    hot, cold = d["hot_rows"], d["cold_rows"]
    check(hot + cold == d.get("size", 100000) and hot == d["hot_morsels"] > 0, d)
    check((hot > cold) == (d["layout"] == LAYOUTS[0]) and hot != cold, d)
    check(0 < d["cold_blocks"] <= d["cold_morsels"] <= cold, d)
    if "size" not in d:
        counts = (93856, 6144, 24) if d["layout"] == LAYOUTS[0] else (4000, 96000, 96)
        check((hot, cold, d["cold_morsels"]) == counts and d["cold_blocks"] == 24, d)
    check(d["copy_ns"] > 0, d)
    check(d["workers_used"] == d["lanes"] and d["effective_workers"] == d["effective"], d)


def layout_keys(d):
    case, times = d["case"], d["phases"]
    keys = {"cold", "hot", "input", "hash", "ordered_hash"} | PHASES[case]
    if case != "sort_control":
        keys.add("reply")
    keys.discard("prepare")
    callback = {"page": "topn", "sort_control": "reply"}.get(case, "prepare")
    for tier in ("hot", "cold"):
        n = d[tier+"_morsels"]
        check(tier in times and times[tier][2] == 1, d)
        for name in ("decode", "projection", callback):
            key = tier+"_"+name
            keys.add(key)
            check(key in times, d)
            count = times[key][2]
            if key == "cold_decode" and d["requested"] > 1:
                check(1 <= count <= n, d)
            else:
                check(count == n, d)
    return keys


def validate_phases(d, expected):
    case = d["case"]
    times = d["phases"]
    check(d["producer_only"] is True and d["copy_ns"] > 0, d)
    keys = layout_keys(d) if "layout" in d else PHASES[case] | {"input", "reply", "hash", "ordered_hash"}
    check(set(times) == keys, d)
    for interval in [*times.values(), d["empty_hook"]]:
        check(len(interval) == 3 and all(type(x) is int and x >= 0 for x in interval)
              and interval[0] > 0 and interval[2] > 0, d)
    check(d["empty_hook"][2] == 10000, d)
    # Top-N enters once more to drain its heap, after all input callbacks.
    if "layout" in d:
        if case == "page":
            check(times["topn"][2] == 1, d)
    else:
        if case == "page":
            batches = times["topn"][2] - 1
        else:
            batches = times["reply" if case == "sort_control" else "prepare"][2]
        check(expected.setdefault("input_batches", batches) == batches, d)
    sql = [v for k, v in times.items() if k not in ("hash", "ordered_hash")]
    check(sum(v[0] for v in sql) <= d["wall_ns"]
          and sum(v[1] for v in sql) <= (d["producer_us"] + 10) * 1000, d)
    if case == "sort_disk":
        check(times["write"][2] == d["partitions"] == d["hooks"][1] + 1
              and times["merge"][2] == 1 and d["bytes"] > 0, d)


def validate_output(d, expected):
    case = d["case"]
    check(d["rows"] == ("20" if case == "page" else str(d.get("size", 100000))), d)
    meta = (d["columns_sha256"], d["schema_sha256"])
    check(expected.setdefault("metadata", meta) == meta, d)
    check(re.fullmatch("[a-f0-9]{64}", d["multiset"]), d)
    key = "page_multiset" if case == "page" else "full_multiset"
    check(expected.setdefault(key, d["multiset"]) == d["multiset"], d)


def validate(d, expected, phases=False):
    c, w = d["case"], d["requested"]
    check(d["label"] == c and d["host"] >= w == d["effective"], d)
    check(d["rss_kib"] > 0 and d["producer_us"] > 0 and d["user_us"] + d["sys_us"] > 0, d)
    check(d["exit"] == d["budget"] == d["active"] == d["spill"] == 0
          and d["empty"] and d["cache"][3:] == [0, 0], d)
    check(0 <= d["startup_ns"] and 0 < d["wall_ns"] <
          d["process_ns"] - d["startup_ns"] - d["open_ns"], d)
    scan = c == "scan" or c in SORT_CASES
    # As in assert_scan_workers, an admitted lane may find the cursor exhausted.
    if c.startswith("join"):
        tasks = w - 1 if c == "join" else 0
        check(d.get("join_tasks") == tasks and d.get("scan_lanes") == 0, d)
        check(d["lanes"] == (w if tasks else 0), d)
    else:
        check(2 <= d["lanes"] <= w if scan and w > 1 else d["lanes"] == 0, d)
    check(0 < d["peak_permits"] <= w, d)
    check((d["partitions"] > 0) == (d["bytes"] > 0) == c.endswith("_disk")
          and d["sorted_disk"] == (c == "sort_disk"), d)
    build, run, candidate = d["hooks"]
    check((build > 0) == c.startswith("join") and (run > 0) == (c == "sort_disk"), d)
    if c.startswith("join"):
        check(d["filter"][0] > 0, d)
    if c in ("exists", "in", "scalar"):
        check(candidate > 0 and min(d["nested"]) > 0, d)
    hashes = tuple(d[k + "_sha256"] for k in ("result", "columns", "schema"))
    check(all(re.fullmatch("[a-f0-9]{64}", x) for x in hashes), d)
    if "layout" in d:
        validate_layout(d)
    if phases:
        validate_phases(d, expected)
    if phases or "layout" in d:
        validate_output(d, expected)
        if c == "sort_control":
            # SQL specifies no row order. Keep each raw digest, compare the bag.
            return
    key = c.removesuffix("_disk")
    signature = (d["rows"], *hashes)
    check(expected.setdefault(key, signature) == signature, d)
    if c in ("sort", "sort_disk", "page"):
        check(re.fullmatch("[a-f0-9]{64}", d["page"]), d)
        check(expected.setdefault("slice", d["page"]) == d["page"], d)


def summarize_calibration(root):
    """Paired runs rotate timing on/off order, with identical single-worker output."""
    expected = {}
    for case in SORT_CASES:
        pairs = []
        for rep in range(12):
            pair = []
            for side in ("off", "on"):
                path = root / side / f"{case}-1-{rep}"
                d = json.loads(path.with_suffix(".json").read_text())
                check((d["case"], d["requested"], d["rep"]) == (case, 1, rep)
                      and int(path.with_suffix(".exit").read_text()) == 0, path)
                check(("phases" in d) == (side == "on"), path)
                validate(d, expected, phases=side == "on")
                pair.append(d)
            check(pair[0]["result_sha256"] == pair[1]["result_sha256"], case)
            if rep >= 2:
                pairs.append([r["wall_ns"] / 1e6 for r in pair])
        off, on = [percentile(list(v), .5) for v in zip(*pairs)]
        delta = percentile([b - a for a, b in pairs], .5)
        print(f"{case} n=10 off_ms={off:.3f} on_ms={on:.3f} paired_delta_ms={delta:.3f}")


def layout_intervals(d):
    # Reconstruct inclusive scan intervals excluding exactly timed sort/merge.
    # Only estimate callback totals. Unsampled work stays in its scan parent.
    times = d["phases"]
    result = {k: v for k, v in times.items() if not k.startswith(("hot_", "cold_"))}
    for tier, stride in (("hot", 256), ("cold", 5)):
        total = list(times[tier])
        for key, (wall, cpu, count) in times.items():
            if not key.startswith(tier+"_"):
                continue
            total[0] += wall
            total[1] += cpu
            scale = count / ((count+stride-1)//stride)
            result[key+" est"] = [wall*scale, cpu*scale, count]
        result[tier] = total
    if "hot_prepare est" in result:
        result["prepare est"] = [a+b for a, b in zip(result["hot_prepare est"], result["cold_prepare est"])]
    return result


def summarize_layouts(root):
    expected = {}
    check(re.fullmatch("[a-f0-9]{64}", (root / "binary.sha256").read_text().strip()), root)
    calibration = []
    for layout in LAYOUTS:
        dest = root / layout
        summarize(dest, True, expected, layout)
        for case in SORT_CASES:
            pairs = []
            for rep in range(12):
                path = dest / "off" / f"{case}-1-{rep}"
                off = json.loads(path.with_suffix(".json").read_text())
                check((off["case"], off["rep"], off["requested"], off["layout"]) ==
                      (case, rep, 1, layout) and "phases" not in off
                      and int(path.with_suffix(".exit").read_text()) == 0, path)
                validate(off, expected)
                on = json.loads((dest / path.name).with_suffix(".json").read_text())
                if rep >= 2:
                    pairs.append((off["wall_ns"]/1e6, on["wall_ns"]/1e6))
            a, b = (percentile(list(col), .5) for col in zip(*pairs))
            delta = percentile([y-x for x, y in pairs], .5)
            calibration.append(f"{layout} {case} n=10 off_ms={a:.3f} on_ms={b:.3f} paired_delta_ms={delta:.3f}")
    (root / "calibration-summary.log").write_text("\n".join(calibration)+"\n")
    for name in ("benchmark-summary.md", "phase-summary.md"):
        (root / name).write_text("\n".join(f"# {layout}\n\n"+(root/layout/name).read_text()
                                           for layout in LAYOUTS))


def phase_rows(case, w, rows):
    if "layout" in rows[0]:
        rows = [r | {"phases": layout_intervals(r)} for r in rows]
    for key in sorted(rows[0]["phases"]):
        samples = [r["phases"][key] for r in rows]
        wall, cpu, count = [percentile(list(col), .5) for col in zip(*samples)]
        shares = [r["phases"][key][1] / (r["producer_us"] * 10) for r in rows]
        share = "-" if key.endswith("hash") else f"{percentile(shares, .5):.3f}"
        yield f"|{case}|{w}|{key}|{wall/1e6:.6f}|{cpu/1e6:.6f}|{share}|{count:g}|"
    wall, cpu = [percentile([r["empty_hook"][i]/10000 for r in rows], .5) for i in (0, 1)]
    yield f"|{case}|{w}|empty|{wall/1e6:.6f}|{cpu/1e6:.6f}|-|1|"


def summarize(root, phases=False, expected=None, layout=None):
    if expected is None:
        if phases and any((root / name).exists() for name in LAYOUTS):
            return summarize_layouts(root)
        expected = {}
    control_hashes = set()
    phase_table = ["## Exclusive producer intervals (medians)", "",
                   "Hashes and empty hook calibration are outside SQL. Empty shows one interval.", "",
                   "|case|w|phase|wall ms|thread CPU ms|% producer CPU|calls|",
                   "|---|---:|---|---:|---:|---:|---:|"]
    ledger = ["## Resource ledger", "",
              "Sums across 10 samples for waits and ObjectCache. Hooks, filter and nested counters per query.", "",
              "|case|w|CPU waits/ns|cache hit/miss/lock/error/cancel|build/run/candidate|filter/pruned|build/plan/probe|",
              "|---|---:|---|---|---|---|---|"]
    lines = ["# C-08.2b Release" if phases else "# C-08.2a Release", "",
             "2 warm-ups excluded, n=10. Wall ms, CPU ms, peak bytes, RSS KiB. "
             "Ratios use medians vs 1. Ledger ranges include all measured runs.", "",
             "|case|w|wall min–max|p50/p95/p99|wall ×|user/sys p50|CPU Δ%|producer p50|RSS|Budget|parts/bytes|lanes/permits|rows|",
             "|---|" + "---:|" * 12]
    if layout:
        lines[0] = "# C-08.2c Release"
        lines[-2] = lines[-2].replace("user/sys p50", "user/sys/total p50")
        phase_table[0] = ("## Producer medians. Hot/cold include sampled children (est), "
                          "exclude direct sort intervals. Calls count all callbacks.")
    for c in SORT_CASES if phases else CASES:
        for w in WORKERS:
            rows = []
            for rep in range(12):
                path = root / f"{c}-{w}-{rep}"
                d = json.loads(path.with_suffix(".json").read_text())
                check((d["case"], d["requested"], d["rep"]) == (c, w, rep)
                      and int(path.with_suffix(".exit").read_text()) == 0, path)
                check(d.get("layout") == layout, path)
                validate(d, expected, phases)
                if phases and c == "sort_control":
                    control_hashes.add(d["result_sha256"])
                if rep >= 2:
                    rows.append(d)

            if phases:
                phase_table.extend(phase_rows(c, w, rows))

            def med(key):
                return percentile([r[key] / 1000 for r in rows], .5)

            def span(key):
                vals = [r[key] for r in rows]
                return f"{min(vals)}–{max(vals)}" if min(vals) != max(vals) else str(vals[0])

            def counters(key, total=False):
                check(all(len(r[key]) == len(rows[0][key]) for r in rows), key)
                groups = zip(*(r[key] for r in rows))
                return "/".join(str(sum(g)) if total else str(sorted(set(g))) for g in groups)

            ledger.append(f"|{c}|{w}|{counters('wait', True)}|{counters('cache', True)}|"
                          f"{counters('hooks')}|{counters('filter')}|{counters('nested')}|")
            times = [r["wall_ns"]/1e6 for r in rows]
            p, q, z = [percentile(times, f) for f in (.5, .95, .99)]
            cpu = percentile([(r["user_us"]+r["sys_us"])/1000 for r in rows], .5)
            if w == 1:
                base, cpu_base = p, cpu
            total_cpu = f"/{cpu:.3f}" if layout else ""
            lines.append(f"|{c}|{w}|{min(times):.3f}–{max(times):.3f}|{p:.3f}/{q:.3f}/{z:.3f}|"
                         f"{p/base:.3f}|{med('user_us'):.3f}/{med('sys_us'):.3f}{total_cpu}|"
                         f"{100*(cpu/cpu_base-1):+.1f}|{med('producer_us'):.3f}|{span('rss_kib')}|"
                         f"{span('budget_peak')}|{span('partitions')}/{span('bytes')}|"
                         f"{span('lanes')}/{span('peak_permits')}|{d['rows']}|")
    if phases:
        if layout:
            lines.extend(["", " ".join(f"{k}={d[k]}" for k in
                          ("hot_rows", "cold_rows", "hot_morsels", "cold_morsels", "cold_blocks"))])
        expected["control_ordered_hash_count"] = len(control_hashes)
        lines += ["", *phase_table]
        (root / "phase-summary.md").write_text("\n".join(phase_table)+"\n")
    lines += ["", *ledger, "", "## Rows, ordered reply, columns and schema SHA-256", "~~~json",
              json.dumps(expected, indent=2), "~~~"]
    (root / "benchmark-summary.md").write_text("\n".join(lines)+"\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output", type=Path)
    parser.add_argument("binary", nargs="?", type=Path)
    parser.add_argument("mode", choices=["smoke"], nargs="?")
    parser.add_argument("--layouts", action="store_true")
    parser.add_argument("--phases", action="store_true")
    parser.add_argument("--sensitivity", action="store_true")
    args = parser.parse_args()
    if args.sensitivity:
        if not args.phases or args.layouts:
            parser.error("--sensitivity requires --phases and excludes --layouts")
        if args.binary:
            run_sensitive(args.binary.resolve(), args.output, args.mode == "smoke")
        if not args.mode:
            summarize_sensitive(args.output)
        parser.exit()
    if args.layouts and not args.phases:
        parser.error("--layouts requires --phases")
    if args.binary and args.layouts:
        run_layouts(args.binary.resolve(), args.output, args.mode == "smoke")
    elif args.binary:
        run(args.binary.resolve(), args.output, args.mode == "smoke", args.phases)
    if not args.mode:
        summarize(args.output, args.phases)
