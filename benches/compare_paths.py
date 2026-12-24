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


SPECIALIZED = {
    "fields": """(function(n) {
        let o = {x:2,y:3}, p = {y:4,x:7}, s = 0, i = 0;
        do {
            let v = (i & 1) ? p : o;
            s += v.x * 3 + v.y * 5;
            i++;
        } while (i < n);
        return s;
    })""",
}


GUARDS = {
    "multi": SPECIALIZED["fields"].replace("v.y * 5", "v.y * 5 + v.x * 7 + v.y * 9"),
    "alternating": PATHS["branch"].replace("x < 128", "(x & 1) < 1"),
    "nested": """(function(n) {
        function inner(x) { return x * 3 + 7; }
        function outer(x) { return inner(x + 1) * 2 - 3; }
        let i = 0, s = 0;
        do { s += outer(i & 255); i++; } while (i < n);
        return s;
    })""",
    "callback": """(function(n) {
        function inner(x) { return x * 3 + 7; }
        function outer(f, x) { return f(x + 1) * 2 + f(x - 1); }
        let i = 0, s = 0;
        do { s += outer(inner, i & 255); i++; } while (i < n);
        return s;
    })""",
}

GUARD_MINIMUM = {"nested": ("nested_calls", 99000), "callback": ("nested_calls", 198000),
                 "multi": ("trace_fields", 395000), "branch": ("paired", 99000),
                 "alternating": ("paired", 99000)}

MINIMUM = {"dense": ("linked", 99000), "short": ("linked", 99000),
           "callee": ("trace_calls", 99000), "fields": ("trace_fields", 198000)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("before", "composed", "adaptive", "pinned"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--calls", type=Path,
                        help="compare linked, cross-call and field builds, using the second positional binary for links")
    parser.add_argument("--fields", type=Path,
                        help="include the field build before dispatch tuning (requires --calls)")
    parser.add_argument("--guards", nargs=2, type=Path, metavar=("NESTED", "PAIRED"),
                        help="compare receiver grouping (second binary), nested calls and paired branches")
    parser.add_argument("--rounds", type=int, default=12)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("expected positive rounds")
    if args.fields and not args.calls:
        parser.error("--fields requires --calls")
    if args.guards and args.calls:
        parser.error("--guards and --calls select separate comparisons")
    env = os.environ.copy()
    for key in ("WUSTITE_NUMBER_BACKEND", "NODE_OPTIONS", "WUSTITE_NO_INLINE"):
        env.pop(key, None)
    cases = CONTROLS | PATHS
    extra = []
    intermediate = ["composed"]
    minimum = {}
    if args.guards:
        args.grouped = args.composed
        args.nested, args.paired = args.guards
        intermediate = ["grouped", "nested", "paired"]
        cases.update(SPECIALIZED | GUARDS)
        extra = ["linked", "trace_calls", "call_exits", "trace_fields", "receiver_checks",
                 "nested_calls", "paired"]
        minimum = MINIMUM | GUARD_MINIMUM
    if args.calls:
        minimum = MINIMUM
        args.linked = args.composed
        intermediate = ["linked", "calls"]
        if args.fields:
            intermediate.append("fields")
        cases.update(SPECIALIZED)
        extra = ["linked", "trace_calls", "call_exits", "trace_fields"]
    modes = ["before", *intermediate, "adaptive", *TIERS]
    binaries = [args.before, *(getattr(args, mode) for mode in intermediate), args.adaptive, args.pinned]
    for i, binary in enumerate(binaries):
        for previous in binaries[:i]:
            if filecmp.cmp(previous, binary, shallow=False):
                parser.error(f"identical input builds: {previous} and {binary}")
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["case", "round", "mode", "result", "call_ns", "number", "mixed",
                     "trace_instructions", "side_traces", "branch_exits", "type_exits", *extra, *TIERS])
    with tempfile.TemporaryDirectory() as tmp:
        for name, src in cases.items():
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
                    if name in minimum and mode in ("adaptive", *TIERS):
                        key, limit = minimum[name]
                        if args.guards and key == "trace_fields" and not 99000 <= int(fields["receiver_checks"]) <= 110000:
                            raise ValueError(f"{name}/{mode} wrong receiver count: {out}")
                        wrong_tier = mode in TIERS and hits[TIERS.index(mode)] != sum(hits)
                        if int(fields.get(key, 0)) < limit or wrong_tier:
                            raise ValueError(f"{name}/{mode} missing {key}: {out}")
                    if name == "call-store" and mode != "before" and int(fields["number_iterations"]) < 99000:
                        raise ValueError(f"lost composed lowering: {out}")
                    elapsed = int(fields["call_ns"])
                    times[mode].append(elapsed)
                    counts = [fields.get(key, '') for key in (
                        "number_iterations", "mixed_iterations", "trace_instructions",
                        "side_traces", "branch_exits", "type_exits", *extra)]
                    writer.writerow([name, r, mode, expected, elapsed, *counts, *hits])
            print(name, *(f"{m}={statistics.median(t)/1e6:.3f}" for m, t in times.items()),
                  file=sys.stderr)


if __name__ == "__main__":
    main()
