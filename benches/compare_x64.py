"""Compare a pinned inferno_aot binary with and without optional x86-64 features."""

import argparse
import ast
import csv
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

from compare_unary import TIERS, run

# Separate ordinary native loops from callback and BigInt runtime measurements.
LOOPS = {
    "sqrt": "Math.sqrt(i)",
    "shifts": "(-17>>>i)+(i<<i)+(-123>>i)",
    "andn": "~i & n",
}
CASES = [
    (name, f"(function(n){{let s=0;for(let i=0;i<n;i++)s+={expr};return s}})", 1_500_000, TIERS)
    for name, expr in LOOPS.items()
] + [
    (
        "map",
        "(function(n){let a=Array(65535).fill(1.25),s=0;"
        "for(let i=0;i<n;i++)s+=a.map(x=>x*1.5+3)[65534];return s})",
        30,
        ("inferno",),
    ),
    (
        "bigint",
        "(function(n){let a=(1n<<2048n)-1n,b=(1n<<2017n)-7n,v=0n;"
        "for(let i=0;i<n;i++)v=a*b;return Number(v&65535n)})",
        20_000,
        ("runtime",),
    ),
]


def measure(binary, rounds, directory):
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["case", "tier", "round", "isa", "call_ns", "result"])
    for name, src, steps, tiers in CASES:
        path = directory / f"{name}.js"
        path.write_text(src, encoding="utf-8")
        os.environ["WUSTITE_X64_BASELINE"] = "1"
        reference = run(binary, "interpret", path, steps, TIERS[0])["result"]
        for r in range(rounds):
            for tier in tiers:
                for isa in ("baseline", "host")[:: 1 if r % 2 else -1]:
                    if isa == "baseline":
                        os.environ["WUSTITE_X64_BASELINE"] = "1"
                    else:
                        os.environ.pop("WUSTITE_X64_BASELINE", None)
                    mode = "interpret" if tier == "runtime" else "jit"
                    row = run(binary, mode, path, steps, tier if tier in TIERS else TIERS[0])
                    if row["result"] != reference:
                        raise ValueError(f"Wrong result for {name} {tier}: {row}")
                    if name in LOOPS:
                        counts = ast.literal_eval(row["iterations"])
                        native = counts[TIERS.index(tier)]
                        if native < steps * 0.99 or sum(counts) != native or row["bailouts"] != "0":
                            raise ValueError(f"Unexpected execution for {name} {tier}: {row}")
                    writer.writerow([name, tier, r + 1, isa, row["call_ns"], reference])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--rounds", type=int, default=11)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("use at least one round")
    with TemporaryDirectory() as tmp:
        measure(args.binary, args.rounds, Path(tmp))
