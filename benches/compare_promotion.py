"""Compare fixed and adaptive scheduling with one jit-inferno jit_tiers binary."""

import argparse
import csv
import os
from pathlib import Path
import statistics
import subprocess
import sys

# Each mode runs in its own process. The Rust driver compares every timed
# result against the interpreter with finite runtime limits.
SUITES = {
    "common": ([], 1_000_000, 21),
    "expanded-hot": (["--expanded-hot"], 1_000_000, 21),
    "expanded": (["--expanded"], 16_384, 21),
    "tiny": (["--tiny"], 512, 640),
}
MODES = {"fixed": ["--fixed"], "adaptive": []}
SHORTCUTS = {"counter", "u16", "u32"}


def verify(row):
    suite, policy = row["suite"], row["policy"]
    _, n, samples = SUITES[suite]
    work = [int(row[f"t{i}_iters"]) for i in (1, 2, 3)]
    reuse = [int(row[f"reuse{i}"]) for i in (2, 3)]
    hot = n == 1_000_000
    adaptive = policy == "adaptive"
    direct = hot and adaptive and row["case"] in SHORTCUTS
    graviton = not direct and not (adaptive and suite == "tiny")
    if (
        policy not in MODES
        or int(row["n"]) != n
        or int(row["decodes"]) != 1
        or int(row["bailouts"]) != 0
        or int(row["direct"]) != int(direct)
        or (direct and work[0] != 131_072)
        or reuse != [int(graviton), int(hot)]
        or [bool(v) for v in work] != [True, graviton, hot]
        or not 0.99 * n * samples <= sum(work) <= n * samples
        or (not graviton and int(row["t2_ns"]) != 0)
    ):
        raise ValueError(f"unexpected promotion or work: {row}")
    if not adaptive and (
        not 262_144 <= work[0] < 262_144 + 65_536
        or (hot and not 8_388_608 <= work[1] < 8_388_608 + 65_536)
    ):
        raise ValueError(f"fixed threshold mismatch: {row}")


def measure(binary, rounds):
    records = []
    env = {k: v for k, v in os.environ.items() if not k.startswith("WUSTITE_")}
    for suite, (flags, _, _) in SUITES.items():
        for i in range(rounds):
            for policy in list(MODES) if i % 2 == 0 else list(reversed(MODES)):
                output = subprocess.check_output(
                    [binary, *flags, *MODES[policy]], text=True, env=env
                )
                for row in csv.DictReader(output.splitlines()):
                    entry = dict(suite=suite, round=i + 1, policy=policy, **row)
                    verify(entry)
                    records.append(entry)
        print(suite, "finished", file=sys.stderr)
    return records


def summarize(records):
    if not records:
        raise ValueError("empty benchmark output")
    print("suite policy total_ms first_ms warm_ms compile_ms direct_per_round")
    rounds = {int(row["round"]) for row in records}
    groups = {suite: [] for suite in SUITES}
    groups.update(long_without_shortcuts=[], all=records)
    checksums = {}
    for row in records:
        verify(row)
        key = (row["suite"], row["case"])
        if checksums.setdefault(key, row["checksum"]) != row["checksum"]:
            raise ValueError(f"checksum mismatch: {row}")
        groups[row["suite"]].append(row)
        if int(row["n"]) == 1_000_000 and row["case"] not in SHORTCUTS:
            groups["long_without_shortcuts"].append(row)
    for suite, subset in groups.items():
        cases = {(r["suite"], r["case"]) for r in subset}
        if suite in SUITES and len(cases) != 5:
            raise ValueError(f"incomplete case set for {suite}")
        for policy in MODES:
            sums = []
            for i in rounds:
                runs = [
                    r for r in subset if r["policy"] == policy and int(r["round"]) == i
                ]
                if (
                    len(runs) != len(cases)
                    or {(r["suite"], r["case"]) for r in runs} != cases
                ):
                    raise ValueError(f"incomplete {suite} {policy} round {i}")
                totals = [
                    sum(int(r[k]) for r in runs)
                    for k in ("total_ns", "cold_ns", "warm_ns")
                ]
                totals.append(sum(int(r[f"t{t}_ns"]) for r in runs for t in (1, 2, 3)))
                sums.append(totals + [sum(int(r["direct"]) for r in runs)])
            *metrics, direct = map(statistics.median, zip(*sums))
            print(suite, policy, *(f"{v / 1e6:.4f}" for v in metrics), direct)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path)
    parser.add_argument("--binary", type=Path, help="omit to summarize an existing CSV")
    parser.add_argument("--rounds", type=int, default=8)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    if args.binary:
        rows = measure(args.binary.resolve(), args.rounds)
        summarize(rows)
        with args.results.open("w", newline="") as stream:
            writer = csv.DictWriter(
                stream, fieldnames=list(rows[0]), lineterminator="\n"
            )
            writer.writeheader()
            writer.writerows(rows)
    else:
        with args.results.open() as stream:
            summarize(list(csv.DictReader(stream)))
