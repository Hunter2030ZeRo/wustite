"""Compare pinned jit_inline binaries, checking results, call sites and native execution."""

import argparse
import csv
import io
import statistics
from pathlib import Path

from compare_surface import TIERS, run

SITES = dict(lower=1, upper=1, clamp=2, product=1, poly=1, bucket=1,
             magnitude=2, clip=3, control=1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--native-baseline", action="store_true",
                        help="require native execution for the earlier binary too")
    args = parser.parse_args()
    modes = [(version, tier) for tier in TIERS for version in ("before", "after")]
    expected = {}
    records = []
    for offset in range(len(modes)):
        for version, tier in modes[offset:] + modes[:offset]:
            binary = getattr(args, version).resolve()
            rows = list(csv.DictReader(io.StringIO(run(binary, tier))))
            if tuple(r["case"] for r in rows) != tuple(SITES):
                raise ValueError(f"Unexpected cases in {version} {tier}")
            for row in rows:
                case = row["case"]
                if row["bits"] != expected.setdefault(case, row["bits"]):
                    raise ValueError(f"Wrong result for {version} {tier} {case}")
                counts = [int(row[k]) for k in ("sd", "g", "i")]
                native = args.native_baseline or version == "after" or case == "control"
                if (sum(counts) != counts[TIERS.index(tier)] or int(row["bailouts"])
                        or int(row["inlined"]) != (SITES[case] if native else 0)
                        or (sum(counts) < 49000 if native else sum(counts) != 0)
                        or (int(row["compile_ns"]) > 0) != native):
                    raise ValueError(f"Unexpected execution in {version} {tier}: {row}")
                records.append(dict(round=offset + 1, version=version, tier=tier, **row))
    with args.output.open("x", newline="") as file:
        writer = csv.DictWriter(file, records[0].keys(), lineterminator="\n")
        writer.writeheader()
        writer.writerows(records)

    print("version tier first_ns warm_ns compile_ns control_warm_ns")
    for version, tier in modes:
        def median(case, key):
            return statistics.median(int(r[key]) for r in records if r["version"] == version
                                     and r["tier"] == tier and r["case"] == case)

        print(version, tier,
              *(sum(median(c, key) for c in SITES if c != "control")
                for key in ("first_ns", "warm_ns", "compile_ns")),
              median("control", "warm_ns"))


if __name__ == "__main__":
    main()
