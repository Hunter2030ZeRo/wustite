"""Compare end-to-end dense callback times in two pinned inferno_aot builds."""

import argparse
import csv
import os
from pathlib import Path
import resource
import sys
from tempfile import TemporaryDirectory

from compare_unary import run


def cases(size):
    last = size - 1
    return [
        ("map", "", f"a.map(x=>x*1.5+3)[{last}]", 4.875),
        ("filter_all", "", "a.filter(x=>x>1).length", size),
        (
            "filter_half",
            f"a.fill(0,0,{size // 2});",
            "a.filter(x=>x>1).length",
            size - size // 2,
        ),
        ("filter_none", "", "a.filter(x=>x<1).length", 0),
        ("reduce", "", "a.reduce((s,x)=>s+x,0)", size * 1.25),
    ]


def faults():
    return resource.getrusage(resource.RUSAGE_CHILDREN).ru_minflt


def measure(args, directory):
    os.sched_setaffinity(0, {args.cpu})
    os.environ.pop("WUSTITE_X64_BASELINE", None)
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(
        ["case", "size", "round", "version", "n", "result", "call_ns", "minor_faults"]
    )
    builds = [("before", args.before), ("after", args.after)]
    for name, setup, expr, result in cases(args.size):
        path = directory / f"{name}.js"
        path.write_text(
            f"(function(n){{let a=Array({args.size}).fill(1.25),s=0;{setup}"
            f"for(let i=0;i<n;i++)s+={expr};return s}})",
            encoding="utf-8",
        )
        for r in range(args.rounds):
            for version, binary in builds[:: -1 if r % 2 else 1]:
                start = faults()
                row = run(binary, "jit", path, args.steps, "inferno")
                if float(row["result"]) != result * args.steps:
                    raise ValueError(f"Unexpected result for {name} {version}: {row}")
                writer.writerow(
                    [
                        name,
                        args.size,
                        r + 1,
                        version,
                        args.steps,
                        row["result"],
                        row["call_ns"],
                        faults() - start,
                    ]
                )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--cpu", type=int, default=2)
    parser.add_argument("--size", type=int, default=65535)
    parser.add_argument("--rounds", type=int, default=7)
    parser.add_argument("--steps", type=int, default=700)
    args = parser.parse_args()
    if not 128 <= args.size <= 65536:
        parser.error("size must be within the dense callback limit (128 to 65536)")
    if args.rounds < 1 or args.steps < 1:
        parser.error("rounds and steps must be positive")
    with TemporaryDirectory() as tmp:
        measure(args, Path(tmp))
