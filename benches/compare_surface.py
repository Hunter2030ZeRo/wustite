"""Rotate fresh jit_surface binaries, checking result bits and native tier selection."""

import argparse
import csv
import io
import os
import statistics
import subprocess
from pathlib import Path

TIERS = ("snakedance", "graviton", "inferno")
CASES = ("codes", "chars", "parts", "join", "keys", "closed", "mapped",
         "selected", "reduced", "stack", "tiny")
BUILTINS = {"mapped", "selected", "reduced"}


def run(binary, tier, *flags):
    env = os.environ.copy()
    env.pop("WUSTITE_NO_INLINE", None)
    env.pop("WUSTITE_NUMBER_BACKEND", None)
    if tier:
        env["WUSTITE_NUMBER_BACKEND"] = tier
    return subprocess.check_output([binary, *flags], text=True, env=env, timeout=60)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", help="previous jit-number-bench binary")
    parser.add_argument("current", help="current jit-number-bench binary")
    parser.add_argument("adaptive", help="current jit-inferno binary")
    parser.add_argument("output", type=Path, help="new output directory")
    args = parser.parse_args()
    modes = [(f"{v}-{tier}", path, tier)
             for v, path in (("before", args.before), ("current", args.current))
             for tier in TIERS]
    modes.append(("adaptive", args.adaptive, None))
    expected = {}
    records = []
    for i in range(len(modes)):
        for mode, path, tier in modes[i:] + modes[:i]:
            rows = list(csv.DictReader(io.StringIO(run(path, tier))))
            if tuple(row["case"] for row in rows) != CASES:
                raise ValueError(f"Unexpected cases in {mode}")
            for row in rows:
                name = row["case"]
                if row["bits"] != expected.setdefault(name, row["bits"]):
                    raise ValueError(f"Wrong result for {mode} {name}")
                counts = [int(row[k]) for k in ("sd_iters", "graviton_iters", "inferno_iters")]
                if not mode.startswith("before") and name not in BUILTINS:
                    if sum(counts) < (4000 if name == "tiny" else 49000) or int(row["bailouts"]):
                        raise ValueError(f"Insufficient native work for {mode} {name}: {row}")
                    if tier and counts[TIERS.index(tier)] != sum(counts):
                        raise ValueError(f"Unexpected tier for {mode} {name}")
                records.append(dict(round=i + 1, mode=mode, **row))
        print(f"Verified round {i + 1}/{len(modes)}", flush=True)

    args.output.mkdir()
    with (args.output / "surface.csv").open("x", newline="") as file:
        writer = csv.DictWriter(file, records[0].keys(), lineterminator="\n")
        writer.writeheader()
        writer.writerows(records)
    def median(mode, case, key):
        return statistics.median(int(r[key]) for r in records
                                 if r["mode"] == mode and r["case"] == case)

    print("case", *(mode for mode, _, _ in modes))
    for case in CASES:
        print(case, *(median(mode, case, "warm_ns") for mode, _, _ in modes))
    for key in ("first_ns", "warm_ns"):
        print("total_without_tiny", key, *(sum(median(mode, case, key)
                                              for case in CASES if case != "tiny")
                                          for mode, _, _ in modes))
    elapsed = {"adaptive": [], "fixed": []}
    with (args.output / "cost.csv").open("x", newline="") as file:
        writer = csv.writer(file, lineterminator="\n")
        writer.writerow(("round", "policy", "elapsed_ns", "sd_iters", "graviton_iters",
                         "inferno_iters", "bailouts"))
        for i in range(10):
            policies = ("adaptive", "fixed")
            for policy in reversed(policies) if i % 2 else policies:
                flags = ["--cost"] + (["--fixed"] if policy == "fixed" else [])
                fields = list(map(int, run(args.adaptive, None, *flags).strip().split(",")))
                if (len(fields) != 5 or min(fields[:3]) <= 0 or fields[-1]
                        or (fields[3] > 0) != (policy == "fixed")):
                    raise ValueError(f"Unexpected tiering for {policy}: {fields}")
                writer.writerow((i + 1, policy, *fields))
                elapsed[policy].append(fields[0])
    for policy, samples in elapsed.items():
        print(policy, "median_ns", statistics.median(samples))


if __name__ == "__main__":
    main()
