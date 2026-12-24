"""Run with an isolated Linux --release kernel test binary."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

if __package__:
    from .c08_multilane_summarize import percentile
else:
    from c08_multilane_summarize import percentile

CASES = "scan join join_disk sort sort_disk page exists in scalar".split()
WORKERS = (1, 2, 4, 8)


def check(ok, context):
    if not ok:
        raise ValueError(context)


def sample(binary, root, db, case, w, rep):
    path = root / f"{case}-{w}-{rep}"
    env = dict(os.environ, C08_DB=str(db), C08_CASE=case, MORS_PARALLEL_WORKERS=str(w))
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
             open_ns=opened, process_ns=end-start, exit=result.returncode)
    if case != "fixture":
        d.update(json.loads(field("DATA")))
        d.update(json.loads(field("END")))
        d.update(item.split("=") for item in field("RESULT").split())
        if case in ("sort", "sort_disk", "page"):
            d["page"] = field("PAGE")
        metric = dict(re.findall(r"(\w+)=(\w+)", field("METRIC")))
        check(metric["requested_workers"] == str(w) and metric["wall_ns"] == str(d["wall_ns"]), path)
    path.with_suffix(".json").write_text(json.dumps(d)+"\n")
    return d


def binary_hash(binary):
    # A large parent RSS at fork can dominate child getrusage after exec.
    digest = hashlib.sha256()
    with binary.open("rb") as source:
        for block in iter(lambda: source.read(65536), b""):
            digest.update(block)
    return digest.hexdigest()


def run(binary, root, smoke):
    root.mkdir()
    digest = binary_hash(binary)
    (root / "binary.sha256").write_text(digest+"\n")
    with tempfile.TemporaryDirectory() as tmp:
        fixture = Path(tmp) / "fixture"
        sample(binary, root, fixture, "fixture", 1, 0)
        for rep in range(1 if smoke else 12):
            for c in CASES:
                for w in WORKERS[rep % 4:] + WORKERS[:rep % 4]:
                    db = Path(tmp) / "sample"
                    shutil.copytree(fixture, db)
                    d = sample(binary, root, db, c, w, rep)
                    shutil.rmtree(db)
                    print(c, w, rep, d["wall_ns"], flush=True)
    check(binary_hash(binary) == digest, binary)


def validate(d, expected):
    c, w = d["case"], d["requested"]
    check(d["label"] == c and d["host"] >= w == d["effective"], d)
    check(d["rss_kib"] > 0 and d["producer_us"] > 0 and d["user_us"] + d["sys_us"] > 0, d)
    check(d["exit"] == d["budget"] == d["active"] == d["spill"] == 0
          and d["empty"] and d["cache"][3:] == [0, 0], d)
    check(0 <= d["startup_ns"] and 0 < d["wall_ns"] <
          d["process_ns"] - d["startup_ns"] - d["open_ns"], d)
    scan = c in ("scan", "sort", "sort_disk", "page")
    # As in assert_scan_workers, an admitted lane may find the cursor exhausted.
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
    key = c.removesuffix("_disk")
    signature = (d["rows"], *hashes)
    check(expected.setdefault(key, signature) == signature, d)
    if c in ("sort", "sort_disk", "page"):
        check(expected.setdefault("slice", d["page"]) == d["page"], d)


def summarize(root):
    expected = {}
    ledger = ["## Resource ledger", "",
              "Sums across 10 samples for waits and ObjectCache. Hooks, filter and nested counters per query.", "",
              "|case|w|CPU waits/ns|cache hit/miss/lock/error/cancel|build/run/candidate|filter/pruned|build/plan/probe|",
              "|---|---:|---|---|---|---|---|"]
    lines = ["# C-08.2a Release", "",
             "2 warm-ups excluded, n=10. Wall ms, CPU ms, peak bytes, RSS KiB. "
             "Ratios use medians vs 1. Ledger ranges include all measured runs.", "",
             "|case|w|wall min–max|p50/p95/p99|wall ×|user/sys p50|CPU Δ%|producer p50|RSS|Budget|parts/bytes|lanes/permits|rows|",
             "|---|" + "---:|" * 12]
    for c in CASES:
        for w in WORKERS:
            rows = []
            for rep in range(12):
                path = root / f"{c}-{w}-{rep}"
                d = json.loads(path.with_suffix(".json").read_text())
                check((d["case"], d["requested"], d["rep"]) == (c, w, rep)
                      and int(path.with_suffix(".exit").read_text()) == 0, path)
                validate(d, expected)
                if rep >= 2:
                    rows.append(d)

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
            lines.append(f"|{c}|{w}|{min(times):.3f}–{max(times):.3f}|{p:.3f}/{q:.3f}/{z:.3f}|"
                         f"{p/base:.3f}|{med('user_us'):.3f}/{med('sys_us'):.3f}|"
                         f"{100*(cpu/cpu_base-1):+.1f}|{med('producer_us'):.3f}|{span('rss_kib')}|"
                         f"{span('budget_peak')}|{span('partitions')}/{span('bytes')}|"
                         f"{span('lanes')}/{span('peak_permits')}|{d['rows']}|")
    lines += ["", *ledger, "", "## Rows, ordered reply, columns and schema SHA-256", "~~~json",
              json.dumps(expected, indent=2), "~~~"]
    (root / "benchmark-summary.md").write_text("\n".join(lines)+"\n")


if __name__ == "__main__":
    output = Path(sys.argv[1])
    if len(sys.argv) > 2:
        run(Path(sys.argv[2]).resolve(), output, sys.argv[3:] == ["smoke"])
    if len(sys.argv) <= 3:
        summarize(output)
