"""Compare two jit_surface binaries built with jit-number-bench,jit-timing."""

import argparse
import csv
import io
import statistics
from pathlib import Path

from compare_surface import BUILTINS, CASES, TIERS, run


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    modes = [(version, tier) for tier in TIERS for version in ("before", "after")]
    expected = {}
    records = []
    for i in range(3 * len(modes)):
        offset = i % len(modes)
        for version, tier in modes[offset:] + modes[:offset]:
            binary = getattr(args, version).resolve()
            rows = list(csv.DictReader(io.StringIO(run(binary, tier))))
            if tuple(r["case"] for r in rows) != CASES:
                raise ValueError(f"Unexpected case list in {version} {tier}")
            for row in rows:
                name = row["case"]
                if row["bits"] != expected.setdefault(name, row["bits"]):
                    raise ValueError(f"Wrong result for {version} {tier} {name}")
                if name not in BUILTINS:
                    counts = [int(row[k]) for k in ("sd_iters", "graviton_iters", "inferno_iters")]
                    if (counts[TIERS.index(tier)] != sum(counts) or int(row["bailouts"])
                            or sum(counts) < (4000 if name == "tiny" else 49000)
                            or not 0 < int(row["emit_ns"]) <= int(row["compile_ns"])
                            or not int(row["image_bytes"])):
                        raise ValueError(f"Unexpected execution in {version} {tier}: {row}")
                records.append(dict(round=i+1, version=version, tier=tier, **row))
    with args.output.open("x", newline="") as file:
        writer = csv.DictWriter(file, records[0].keys(), lineterminator="\n")
        writer.writeheader()
        writer.writerows(records)
    print("version tier bytes emit_ns compile_ns first_ns warm_ns map_ns filter_ns reduce_ns")
    for version, tier in modes:
        grouped = {case: [row for row in records if row["version"] == version
                          and row["tier"] == tier and row["case"] == case] for case in CASES}

        def median(case, key):
            return statistics.median(int(r[key]) for r in grouped[case])

        keys = ("image_bytes", "emit_ns", "compile_ns", "first_ns", "warm_ns")
        print(version, tier,
              *(sum(median(c, key) for c in CASES if c not in BUILTINS) for key in keys),
              *(median(c, "warm_ns") for c in CASES if c in BUILTINS))


if __name__ == "__main__":
    main()
