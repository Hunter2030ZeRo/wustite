"""Compare adaptive binaries and pinned Number tiers using the selected js_workloads suite."""

import argparse
import csv
import filecmp
import os
import statistics
import subprocess
import sys

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("previous")
parser.add_argument("current")
parser.add_argument("pinned")
parser.add_argument("--coverage", action="store_true", help="Run only the seven new JIT cases")
parser.add_argument("--raw", type=argparse.FileType("x"), help="Save per-process results as CSV")
args = parser.parse_args()
if filecmp.cmp(args.previous, args.current, shallow=False):
    raise ValueError("Identical baseline and current executables. Rebuild with separate target directories.")
suite, expected = ("--coverage", 7) if args.coverage else ("--extended", 18)
raw = None
tiers = ["snakedance", "graviton", "inferno"]
modes = ["previous", "current", *tiers]
results = {}
checksums = {}
for i in range(len(modes)):
    for mode in modes[i:] + modes[:i]:
        env = os.environ.copy()
        for key in ["WUSTITE_NO_INLINE", "WUSTITE_DUMP", "WUSTITE_MAP_STATS"]:
            env.pop(key, None)
        exe = {"previous": args.previous, "current": args.current}.get(mode, args.pinned)
        if mode in tiers:
            env["WUSTITE_NUMBER_BACKEND"] = mode
        else:
            env.pop("WUSTITE_NUMBER_BACKEND", None)
        text = subprocess.check_output([exe, suite], env=env, text=True)
        rows = list(csv.DictReader(text.splitlines()))
        if len(rows) != expected or len({row["case"] for row in rows}) != expected:
            raise ValueError(f"Expected the {suite} suite from {mode}")
        for row in rows:
            case = row["case"]
            if args.raw:
                if raw is None:
                    raw = csv.writer(args.raw, lineterminator="\n")
                    raw.writerow(["round", "backend", *row])
                raw.writerow([i + 1, mode, *row.values()])
            if checksums.setdefault(case, row["checksum"]) != row["checksum"]:
                raise ValueError(f"Checksum mismatch for {mode} on {case}")
            if mode != "previous" and case != "strings/concat":
                if float(row["native_pct"]) < 99 or int(row["bailouts"]):
                    raise ValueError(f"Unexpected fallback for {mode} on {case}")
            results.setdefault(case, {}).setdefault(mode, []).append(int(row["median_ns"]))
        print(f"Round {i + 1} {mode} verified", file=sys.stderr)

writer = csv.writer(sys.stdout, lineterminator="\n")
writer.writerow(["case", *(mode + "_ns" for mode in modes), "previous_over_current"])
for case, timings in results.items():
    if any(len(timings[mode]) != len(modes) for mode in modes):
        raise ValueError(f"Missing measurements for {case}")
    times = [statistics.median(timings[mode]) for mode in modes]
    writer.writerow([case, *times, f"{times[0] / times[1]:.3f}"])
