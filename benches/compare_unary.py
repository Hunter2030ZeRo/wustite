"""Compare pinned Number backends using two inferno_aot example binaries."""

import argparse
import ast
import csv
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory

TIERS = ("snakedance", "graviton", "inferno")


def run(binary, mode, source, steps, tier):
    env = dict(os.environ, WUSTITE_NUMBER_BACKEND=tier)
    env.pop("WUSTITE_NO_INLINE", None)
    output = subprocess.check_output(
        [binary, mode, source, str(steps)], text=True, env=env, timeout=30
    )
    return dict(re.findall(r"(\w+)=(\[[^\]]+\]|\S+)", output))


def measure(args, directory):
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(
        [
            "case",
            "tier",
            "round",
            "version",
            "call_ns",
            "compile_ns",
            "iterations",
            "result",
        ]
    )
    for method in ("sqrt", "fround", "sign", "clz32"):
        source = directory / f"{method}.js"
        source.write_text(
            "(function(n){let s=0;for(let i=0;i<n;i++)s+=Math."
            + method
            + "(i);return s})",
            encoding="utf-8",
        )
        reference = run(args.after, "interpret", source, args.steps, TIERS[0])["result"]
        # The older compiler has no intrinsic for sign or clz32.
        versions = [("after", args.after)]
        if method in ("sqrt", "fround"):
            versions.insert(0, ("before", args.before))
        for r in range(args.rounds):
            start = r % len(TIERS)
            for tier in TIERS[start:] + TIERS[:start]:
                for version, binary in versions[:: 1 if r % 2 else -1]:
                    row = run(binary, "jit", source, args.steps, tier)
                    it = ast.literal_eval(row["iterations"])
                    index = TIERS.index(tier)
                    compiled = ast.literal_eval(row["jit_ns"])[index]
                    if (
                        row["result"] != reference
                        or it[index] < 0.99 * args.steps
                        or sum(it) != it[index]
                        or row["bailouts"] != "0"
                        or row["aot"] != "false"
                    ):
                        raise ValueError(
                            f"Unexpected execution for {method} {tier}: {row}"
                        )
                    writer.writerow(
                        [
                            method,
                            tier,
                            r + 1,
                            version,
                            row["call_ns"],
                            compiled,
                            it[index],
                            reference,
                        ]
                    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--rounds", type=int, default=11)
    parser.add_argument("--steps", type=int, default=1_500_000)
    options = parser.parse_args()
    if options.rounds < 1 or options.steps < 10000:
        parser.error("use at least one round and 10,000 steps")
    with TemporaryDirectory() as tmp:
        measure(options, Path(tmp))
