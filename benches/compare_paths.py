"""Isolate call/store composition and synchronous path tracing on x86-64."""

import argparse
import csv
import filecmp
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys
import tempfile

from compare_mixed import EXTENDED, TIERS

# Keep the loop shape fixed while varying the call and the store independently.
COMPOSED = EXTENDED["function"][1]
INLINE = COMPOSED.replace("mix(i, 2, i + 3)", "(i * 2 + (i + 3)) / 3")


def local(source):
    return source.replace("o.x =", "const value =").replace("s += o.x", "s += value")


def arithmetic(body):
    return f"""(function(n) {{
        let i = 0, s = 0;
        const o = {{x:0, y:0}};
        do {{
            let x = i & 255;
            {body}
            o.x = i;
            o.y = s;
            i++;
        }} while (i < n);
        return s;
    }})"""


CONTROLS = {"call-store": COMPOSED, "call-local": local(COMPOSED),
            "inline-store": INLINE, "inline-local": local(INLINE)}
PATHS = {
    "dense": arithmetic("let t = x;" + "t = t * 3 + 7; t = t * 5 - 11; t = t / 2 + 1;" * 3 + "s += t;"),
    "repeated": arithmetic("s += x*x + x*x + x*x + x*x + x*x;"),
    "short": arithmetic("s += ((x * 3 + 7) * 5 - 11) / 2 + 1;"),
    "branch": """(function(n) {
        let o = {}, i = 0, s = 0;
        do {
            let x = i & 255;
            if (x < 128) { s += x * 3 + 7; } else { s += x / 2 - 11; }
            o.x = i;
            i++;
        } while (i < n);
        return s;
    })""",
    "callee": """(function(n) {
        function f(x) { if (x < 128) return x * 3 + 7; return x / 2 - 11; }
        let i = 0, s = 0;
        do { s += f(i & 255); i++; } while (i < n);
        return s;
    })""",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("before", "composed", "adaptive", "pinned"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--rounds", type=int, default=12)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("expected positive rounds")
    if filecmp.cmp(args.adaptive, args.pinned, shallow=False):
        parser.error("adaptive and pinned binaries must be different")
    env = os.environ.copy()
    for key in ("WUSTITE_NUMBER_BACKEND", "NODE_OPTIONS", "WUSTITE_NO_INLINE"):
        env.pop(key, None)
    modes = ["before", "composed", "adaptive", *TIERS]
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["case", "round", "mode", "result", "call_ns", "number", "mixed",
                     "trace_instructions", "side_traces", "branch_exits", "type_exits", *TIERS])
    with tempfile.TemporaryDirectory() as tmp:
        for name, src in (CONTROLS | PATHS).items():
            path = Path(tmp) / f"{name}.js"
            path.write_text(src)
            expected = subprocess.check_output(
                ["node", "-e", f"console.log({src}(100000))"], env=env, text=True
            ).strip()
            times = {mode: [] for mode in modes}
            for r in range(args.rounds):
                k = r % len(modes)
                for mode in modes[k:] + modes[:k]:
                    binary = args.pinned if mode in TIERS else getattr(args, mode)
                    run_env = dict(env, WUSTITE_NUMBER_BACKEND=mode) if mode in TIERS else env
                    out = subprocess.check_output(
                        [binary.resolve(), "jit", path, "100000"], text=True, env=run_env, timeout=60
                    )
                    fields = dict(re.findall(r"(\w+)=(\[[^\]]+\]|\S+)", out))
                    hits = json.loads(fields.get("trace_executions", "[0,0,0]"))
                    if fields["result"] != expected:
                        raise ValueError(f"{name}/{mode} expected {expected}: {out}")
                    if name in PATHS and name != "callee" and mode not in ("before", "composed"):
                        if not sum(hits) or (mode in TIERS and hits[TIERS.index(mode)] != sum(hits)):
                            raise ValueError(f"{name}/{mode} missing path coverage: {out}")
                        if name == "branch" and not int(fields["side_traces"]):
                            raise ValueError(f"missing branch alternative: {out}")
                    if name == "call-store" and mode != "before" and int(fields["number_iterations"]) < 99000:
                        raise ValueError(f"lost composed lowering: {out}")
                    elapsed = int(fields["call_ns"])
                    times[mode].append(elapsed)
                    counts = [fields.get(key, '') for key in (
                        "number_iterations", "mixed_iterations", "trace_instructions",
                        "side_traces", "branch_exits", "type_exits")]
                    writer.writerow([name, r, mode, expected, elapsed, *counts, *hits])
            print(name, *(f"{m}={statistics.median(t)/1e6:.3f}" for m, t in times.items()),
                  file=sys.stderr)


if __name__ == "__main__":
    main()
