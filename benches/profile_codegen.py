"""Count steady-state work in pinned Number tiers on a Linux Intel P-core."""

import argparse
import ast
import csv
from collections import defaultdict
from statistics import median
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory

from compare_unary import TIERS, run

LOOPS = {
    "ema": "s=s*0.99+i*0.01",
    "sqrt": "s+=Math.sqrt(i)",
    "bits": "s=(s+i)&65535",
    "shifts": "s+=(-17>>>i)+(i<<i)+(-123>>i)",
    "andn": "s+=~i & n",
    "imul": "s=Math.imul(s+i,31)",
    "mask": "s+=a[i&3]",
    "mod4": "s+=a[i%4]",
    "mod3": "s+=a[i%3]",
    "char": "s+=a.charCodeAt(i%5)",
}
WORDS = {
    "chain": "s+=((i^13)<<3)&255",
    "rhs": "s+=(i^n)+(i&n)+(i|n)",
    "shift_xor": "s+=((i<<i)^(7>>>i))&65535",
    "reverse": "s+=(n & (i << 3)) | 1",
    "join": "s+=(i<100?(i<<i):(i>>>3))^n",
    "diamond": "s+=((i&1)?(i^13):(i>>>3))&255",
    "shift_mask": "s+=((i>>>1) | (i<<1)) & 65535",
}
EVENTS = (
    "cycles",
    "instructions",
    "branches",
    "branch-misses",
    "fp_arith_inst_retired.scalar_double",
    "arith.div_active",
)
SIZES = (500_000, 12_500_000)


def source(name):
    setup = ""
    if name in ("mask", "mod4", "mod3"):
        setup = "let a=new Float64Array([1,2,3,4]);"
    if name == "char":
        setup = "let a='hello';"
    return (
        "(function(n){"
        + setup
        + "let s=0;for(let i=0;i<n;i++)"
        + (WORDS[name] if name in WORDS else LOOPS[name])
        + ";return s})"
    )


def count(binary, path, tier, size, pmu):
    events = ",".join(f"{pmu}/{event}/u" for event in EVENTS)
    proc = subprocess.run(
        ["perf", "stat", "-x,", "-e", events, "--", binary, "jit", path, str(size)],
        env=dict(os.environ, WUSTITE_NUMBER_BACKEND=tier, LC_ALL="C"),
        capture_output=True,
        text=True,
        timeout=30,
        check=True,
    )
    data = dict(re.findall(r"(\w+)=(\[[^\]]+\]|\S+)", proc.stdout))
    iterations = ast.literal_eval(data["iterations"])
    native = iterations[TIERS.index(tier)]
    if native < 0.99 * size or sum(iterations) != native or data["bailouts"] != "0":
        raise ValueError(f"Unexpected tier or bailout for {path.stem} {tier}: {data}")
    counts = {}
    for row in csv.reader(proc.stderr.splitlines()):
        if len(row) >= 5 and row[2].startswith(pmu + "/"):
            if float(row[4]) < 99.9:
                raise ValueError(f"Multiplexed counters: {row}")
            counts[row[2].split("/")[1]] = int(row[0])
    return [
        data["result"],
        native,
        data["call_ns"],
        sum(ast.literal_eval(data["jit_ns"])),
        *(counts[event] for event in EVENTS),
    ]


def measure(args, root):
    os.sched_setaffinity(0, {args.cpu})
    os.environ.pop("WUSTITE_X64_BASELINE", None)
    out = csv.writer(sys.stdout, lineterminator="\n")
    header = [
        "case",
        "tier",
        "round",
        "n",
        "result",
        "native",
        "call_ns",
        "jit_ns",
        *EVENTS,
    ]
    versions = [(args.binary, [])]
    cases = LOOPS
    if args.compare_words:
        header.append("version")
        versions = [(args.binary, ["before"]), (args.compare_words, ["after"])]
        cases = ["shifts", *WORDS, "bits", "mask"]
    out.writerow(header)
    for name in cases:
        path = root / f"{name}.js"
        path.write_text(source(name), encoding="utf-8")
        ref = run(args.binary, "interpret", path, SIZES[0], TIERS[0])["result"]
        results = {SIZES[0]: ref}
        if args.verify_long:
            results[SIZES[1]] = run(args.binary, "interpret", path, SIZES[1], TIERS[0])[
                "result"
            ]
        for r in range(args.rounds):
            start = r % len(TIERS)
            tiers = (
                ["graviton"] if args.compare_words else TIERS[start:] + TIERS[:start]
            )
            for binary, version in versions[:: -1 if r % 2 else 1]:
                for tier in tiers:
                    for size in SIZES[:: 1 if r % 2 else -1]:
                        row = count(binary, path, tier, size, args.pmu)
                        if results.setdefault(size, row[0]) != row[0]:
                            raise ValueError(f"Result mismatch: {name} {tier} {size}")
                        out.writerow([name, tier, r + 1, size, *row, *version])
            sys.stdout.flush()


def summarize(path):
    pairs = defaultdict(dict)
    values = defaultdict(list)
    with path.open() as f:
        rows = csv.DictReader(f)
        columns = ["case", "tier"]
        if "version" in (rows.fieldnames or []):
            columns.append("version")
        for row in rows:
            key = tuple(row[col] for col in columns)
            pairs[key, row["round"]][int(row["n"])] = row
    for (key, _), pair in pairs.items():
        small, large = (pair[n] for n in SIZES)
        delta = SIZES[1] - SIZES[0]
        values[key].append(
            [(int(large[k]) - int(small[k])) / delta for k in ("call_ns", *EVENTS)]
        )
    out = csv.writer(sys.stdout, lineterminator="\n")
    out.writerow([*columns, "pairs", "ns", *EVENTS])
    for key, samples in values.items():
        out.writerow(
            [*key, len(samples), *(round(median(v), 6) for v in zip(*samples))]
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, nargs="?")
    parser.add_argument(
        "--compare-words",
        type=Path,
        metavar="AFTER",
        help="alternate the two builds on Graviton word loops",
    )
    parser.add_argument("--summarize", type=Path, metavar="CSV")
    parser.add_argument(
        "--verify-long", action="store_true", help="also interpret the larger input"
    )
    parser.add_argument("--cpu", type=int, default=2)
    parser.add_argument("--pmu", default="cpu_core")
    parser.add_argument("--rounds", type=int, default=5)
    args = parser.parse_args()
    if args.summarize:
        summarize(args.summarize)
        sys.exit()
    if not args.binary or args.rounds < 1:
        parser.error("provide a binary and at least one round")
    with TemporaryDirectory() as tmp:
        measure(args, Path(tmp))
