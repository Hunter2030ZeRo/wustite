"""Run the simple-statistics driver on Wustite and three external JS engines."""

import argparse
import csv
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile

ENGINE = Path(__file__).resolve().parents[1] / "core/engine"
TIERS = ("snakedance", "graviton", "inferno")
# IEEE-754 bits from the interpreter reference in docs/measurements/jit-library.csv.
EXPECTED = {
    "sumSimple": "c00edb6db6db6db9",
    "sum": "c00edb6db6db6db9",
    "rootMeanSquare": "4010a8fbec351c40",
    "max": "401c924924924925",
    "min": "c01c924924924925",
    "product": "3fefe40c5c026fd6",
}


def run(mode, command):
    env = os.environ.copy()
    for key in ("WUSTITE_NUMBER_BACKEND", "WUSTITE_NO_INLINE", "NODE_OPTIONS"):
        env.pop(key, None)
    if mode in TIERS:
        env["WUSTITE_NUMBER_BACKEND"] = mode
    text = subprocess.check_output(command, env=env, text=True, timeout=120)
    output, *counters = text.splitlines()
    results = json.loads(output)
    if [r["name"] for r in results] != list(EXPECTED):
        raise ValueError(f"{mode}: missing or reordered exports")
    native = mode in TIERS or mode in ("adaptive", "previous")
    if len(counters) != (len(results) if native else 0):
        raise ValueError(f"{mode}: unexpected counter output")
    rows = []
    for i, result in enumerate(results):
        name = result["name"]
        checksum = result["checksum"]
        if checksum != EXPECTED[name]:
            raise ValueError(f"{mode} {name}: unexpected result bits {checksum}")
        samples = result["batches"]
        calls = result["calls"]
        if calls != 64 or len(samples) != 11 or min(samples) <= 0:
            raise ValueError(f"{mode} {name}: invalid batch timings")
        stats = [""] * 6
        if native:
            export, *fields = counters[i].split(",")
            stats = list(map(int, fields))
            if len(stats) == 4:
                # Older binaries predate the guarded promotion trial.
                stats.extend(["", ""])
            if export != name or len(stats) != 6 or stats[3] != 0:
                raise ValueError(f"{mode} {name}: unexpected JIT counters {counters[i]}")
            iterations = sum(stats[:3])
            if iterations < 0.99 * (1 + (len(samples) + 1) * calls) * 16384:
                raise ValueError(f"{mode} {name}: insufficient native coverage")
            if mode in TIERS and stats[TIERS.index(mode)] != iterations:
                raise ValueError(f"{mode} {name}: wrong pinned backend")
        warm = statistics.median(samples) / calls
        rows.append([mode, name, result["first"], warm, checksum, *stats, *samples])
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("adaptive", help="jit_library built with jit-inferno")
    parser.add_argument("--previous", help="also run a previous adaptive jit_library binary")
    parser.add_argument("--pinned", help="also run jit_library built with jit-number-bench")
    parser.add_argument("--node", default="node")
    parser.add_argument("--jsc", default="jsc")
    parser.add_argument("--js", default="js140", help="SpiderMonkey shell")
    parser.add_argument("--raw", type=Path, help="new CSV for all batch times and counters")
    args = parser.parse_args()
    if args.raw and args.raw.exists():
        parser.error(f"output already exists: {args.raw}")
    rows = []
    with tempfile.TemporaryDirectory() as directory:
        script = Path(directory) / "simple-statistics.cjs"
        bundle = ENGINE / "tests/assets/simple-statistics/simple-statistics.min.js"
        driver = ENGINE / "examples/jit_library.js"
        script.write_bytes(bundle.read_bytes() + b"\n" + driver.read_bytes())
        commands = {
            "adaptive": [args.adaptive, "--peers"],
            "v8": [args.node, script],
            "jsc": [args.jsc, script],
            "spidermonkey": [args.js, script],
        }
        if args.pinned:
            commands.update({tier: [args.pinned, "--peers"] for tier in TIERS})
        if args.previous:
            commands["previous"] = [args.previous, "--peers"]
        modes = list(commands)
        for i in range(len(modes)):
            for mode in modes[i:] + modes[:i]:
                rows.extend([[i + 1, *row] for row in run(mode, commands[mode])])
            print(f"Verified round {i + 1}/{len(modes)}", file=sys.stderr)

    if args.raw:
        with args.raw.open("x", newline="") as target:
            writer = csv.writer(target, lineterminator="\n")
            writer.writerow([
                "round", "engine", "function", "first_ns", "warm_ns", "checksum",
                "sd_iters", "graviton_iters", "inferno_iters", "bailouts", "trials", "rollbacks",
                *(f"batch_{i}_ns" for i in range(1, 12)),
            ])
            writer.writerows(rows)
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["metric", "function", *modes])
    for col, label in [(3, "first_us"), (4, "warm_us")]:
        totals = [0.0] * len(modes)
        for name in EXPECTED:
            times = [
                statistics.median(r[col] for r in rows if r[1:3] == [mode, name]) / 1000
                for mode in modes
            ]
            writer.writerow([label, name, *(f"{t:.3f}" for t in times)])
            totals = [a + b for a, b in zip(totals, times)]
        writer.writerow([label, "sum_of_medians", *(f"{t:.3f}" for t in totals)])


if __name__ == "__main__":
    main()
