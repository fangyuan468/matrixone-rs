#!/usr/bin/env python3
"""Summarize opt-in diagnostics for a single isolated workload window."""
import argparse
import json
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("--successful-updates", type=int, required=True)
    args = parser.parse_args()
    if args.successful_updates < 0:
        parser.error("successful updates cannot be negative")
    candidates = pairs = singles = 0
    for line in args.log.read_text(errors="strict").splitlines():
        if line == "paired_wal ready_candidate=1":
            candidates += 1
        elif line == "paired_wal ordinary_sync_commit=1":
            singles += 1
        elif line == "paired_wal durable_native_commits=2 successful_flushes=1 group_size=2":
            pairs += 1
    denominator = args.successful_updates
    print(json.dumps({
        "successful_updates": denominator,
        "ready_candidates": candidates,
        "successful_pair_groups": pairs,
        "pair_native_commits": pairs * 2,
        "pair_successful_flushes": pairs,
        "group_size_histogram": {"2": pairs},
        "ordinary_sync_commits_all_writes": singles,
        "paired_commits_per_successful_update": pairs * 2 / denominator if denominator else None,
        "limitations": "Counts apply only to this isolated diagnostic window; ordinary commits include internal writes, and other WAL syncs are not counted. Candidate counts include attempted updates and need not equal successes.",
    }, indent=2))


if __name__ == "__main__":
    main()
