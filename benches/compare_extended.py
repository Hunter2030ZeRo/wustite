"""Compare adaptive binaries and pinned Number tiers using js_workloads --extended."""

import csv
import os
import statistics
import subprocess
import sys

previous, current, pinned = sys.argv[1:]
tiers = ["snakedance", "graviton", "inferno"]
modes = ["previous", "current", *tiers]
results = {}
checksums = {}
for i in range(len(modes)):
    for mode in modes[i:] + modes[:i]:
        env = os.environ.copy()
        for key in ["WUSTITE_NO_INLINE", "WUSTITE_DUMP", "WUSTITE_MAP_STATS"]:
            env.pop(key, None)
        exe = {"previous": previous, "current": current}.get(mode, pinned)
        if mode in tiers:
            env["WUSTITE_NUMBER_BACKEND"] = mode
        else:
            env.pop("WUSTITE_NUMBER_BACKEND", None)
        text = subprocess.check_output([exe, "--extended"], env=env, text=True)
        rows = list(csv.DictReader(text.splitlines()))
        if len(rows) != 18 or len({row["case"] for row in rows}) != 18:
            raise ValueError(f"Expected the extended suite from {mode}")
        for row in rows:
            case = row["case"]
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
