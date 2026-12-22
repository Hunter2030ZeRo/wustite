"""Run release binaries on the same CPU. See docs/jit-measurements.md."""

import argparse
import csv
import os
from pathlib import Path
import statistics
import subprocess
import sys


def measure(directory, group, names, rounds, destination):
    pinned = group == "pinned"
    expected = {}
    records = []
    for i in range(rounds):
        order = names[i % len(names) :] + names[: i % len(names)]
        for name in order:
            env = os.environ.copy()
            for key in list(env):
                if key.startswith("WUSTITE_"):
                    del env[key]
            binary = name
            if pinned:
                binary = (
                    "old-number"
                    if name in ("old-snakedance", "cranelift", "llvm")
                    else "jit-number-bench"
                )
                env["WUSTITE_NUMBER_BACKEND"] = name.removeprefix("old-")
            cmd = [directory / binary]
            # The historical experiment assumes sequential fixed thresholds.
            if not pinned:
                cmd.append("--fixed")
            if group.startswith("expanded"):
                cmd.append("--" + group)
            output = subprocess.check_output(cmd, text=True, env=env)
            rows = list(csv.DictReader(output.splitlines()))
            count = 13 if pinned else 5
            if len(rows) != count or len({row["case"] for row in rows}) != count:
                raise ValueError(f"{group} {name}: unexpected case count")
            for row in rows:
                case = row["case"]
                if expected.setdefault(case, row["checksum"]) != row["checksum"]:
                    raise ValueError(f"{name}: wrong result for {case}")
                if pinned:
                    row["t1_iters"] = row.pop("sd_iters")
                    row["t2_iters"] = row.pop(
                        "clif_iters" if "clif_iters" in row else "graviton_iters"
                    )
                    row["t3_iters"] = row.pop(
                        "llvm_iters" if "llvm_iters" in row else "inferno_iters"
                    )
                verify_work(group, name, row)
                records.append(dict(round=i + 1, backend=name, **row))
            if len(expected) != count:
                raise ValueError("Case sets differ")
        print(group, i + 1, "verified", file=sys.stderr, flush=True)
    with (destination / (group + ".csv")).open("w", newline="") as stream:
        writer = csv.DictWriter(
            stream, fieldnames=list(records[0]), lineterminator="\n"
        )
        writer.writeheader()
        writer.writerows(records)


def verify_work(group, name, row):
    work = [int(row[f"t{i}_iters"]) for i in (1, 2, 3)]
    depth = {
        "snakedance": 1,
        "old-snakedance": 1,
        "jit-cranelift": 2,
        "jit-graviton": 2,
        "jit-llvm": 3,
        "jit-inferno": 3,
        "graviton": 2,
        "cranelift": 2,
        "llvm": 3,
        "inferno": 3,
    }[name]
    if group == "pinned":
        active = [] if row["case"] == "strings/concat" else [depth]
        if active and float(row["native_pct"]) < 99:
            raise ValueError(f"Insufficient coverage: {row}")
    else:
        expected_n = 16_384 if group == "expanded" else 1_000_000
        if int(row["n"]) != expected_n:
            raise ValueError(f"Unexpected trip count: {row}")
        if group.startswith("expanded") and name == "jit-llvm":
            depth = 0
        elif group == "expanded":
            depth = min(depth, 2)
        active = list(range(1, depth + 1))
        if int(row["decodes"]) != 1 or any(
            int(row[f"reuse{i}"]) != int(i <= depth) for i in (2, 3)
        ):
            raise ValueError(f"Unexpected map use: {row}")
        expected = expected_n * 21
        if active and not 0.99 * expected <= sum(work) <= expected:
            raise ValueError(f"Insufficient native work: {row}")
    if [i for i, n in enumerate(work, 1) if n] != active or (
        active and int(row["bailouts"])
    ):
        raise ValueError(f"Unexpected tier or bailout for {name}: {row}")


def summarize(directory):
    for group in ("automatic", "pinned", "expanded", "expanded-hot"):
        if group == "expanded-hot" and not (directory / "expanded-hot.csv").exists():
            continue
        with (directory / (group + ".csv")).open() as stream:
            rows = list(csv.DictReader(stream))
        for row in rows:
            verify_work(group, row["backend"], row)
        metrics = (
            ["compile_ns", "median_ns"]
            if group == "pinned"
            else ["total_ns", "warm_ns", "t1_ns", "t2_ns", "t3_ns"]
        )
        print(group, *metrics)
        for name in dict.fromkeys(r["backend"] for r in rows):
            subset = [
                r
                for r in rows
                if r["backend"] == name and r["case"] != "strings/concat"
            ]
            rounds = sorted({r["round"] for r in subset})
            print(
                name,
                *(
                    statistics.median(
                        sum(int(r[key]) for r in subset if r["round"] == run)
                        for run in rounds
                    )
                    for key in metrics
                ),
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path)
    parser.add_argument("--binaries", type=Path, help="omit to summarize existing CSVs")
    parser.add_argument("--rounds", type=int, default=5)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    if args.binaries:
        args.results.mkdir(parents=True, exist_ok=True)
        for suite, modes in [
            (
                "automatic",
                [
                    "snakedance",
                    "jit-cranelift",
                    "jit-graviton",
                    "jit-llvm",
                    "jit-inferno",
                ],
            ),
            ("expanded", ["jit-llvm", "jit-inferno"]),
            ("expanded-hot", ["snakedance", "jit-graviton", "jit-inferno"]),
            (
                "pinned",
                [
                    "old-snakedance",
                    "snakedance",
                    "cranelift",
                    "graviton",
                    "llvm",
                    "inferno",
                ],
            ),
        ]:
            measure(args.binaries.resolve(), suite, modes, args.rounds, args.results)
    summarize(args.results)
