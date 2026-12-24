"""Measure single-call mixed loops using the inferno_aot example in JIT mode."""

import argparse
import csv
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys
import tempfile

TIERS = ("snakedance", "graviton", "inferno")
CASES = {
    "keys": (100_000, """(function(n) {
        const keys = Array.from({length:128}, (_, i) => "p" + i);
        const o = {};
        let s = 0;
        for (let i = 0; i < n; i++) {
            const k = keys[i & 127];
            o[k] = (o[k] || 0) + i;
            s += o[k];
        }
        return s;
    })"""),
    "compound": (100_000, """(function(n) {
        let o = {a:1, b:2}, s = 0;
        for (let i = 0; i < n; i++) {
            const k = i & 1 ? 'a' : 'b';
            o[k] += i;
            s += o[k];
        }
        return s;
    })"""),
    "json": (4096, """(function(n) {
        const texts = Array.from({length:256}, (_, i) =>
            JSON.stringify({id:i, user:"user" + i, items:[i,2,3]}));
        let s = 0;
        for (let i = 0; i < n; i++) {
            const v = JSON.parse(texts[i & 255]);
            v.id += i;
            s += JSON.stringify(v).length + v.items[0];
        }
        return s;
    })"""),
    "regex": (16384, """(function(n) {
        const texts = Array.from({length:256}, (_, i) => "item-" + i + "@test.example");
        const pat = /^item-([0-9]+)@([a-z]+)[.]example$/;
        let s = 0;
        for (let i = 0; i < n; i++) {
            const m = pat.exec(texts[i & 255]);
            s += Number(m[1]) + m[2].length;
        }
        return s;
    })"""),
}


EXTENDED = {
    "string": (32768, """(function(n) {
        const t = "hello-😄-world";
        let s = 0;
        for (let i = 0; i < n; i++) {
            const a = t.slice(i & 3, 9);
            s += a.length + a.charCodeAt(1) + a.includes("-");
        }
        return s;
    })"""),
    "test": (32768, """(function(n) {
        const r = /^item-[0-9]+$/, texts = ["item-12", "x"];
        let s = 0;
        for (let i = 0; i < n; i++) s += r.test(texts[i & 1]);
        return s;
    })"""),
    "function": (100_000, """(function(n) {
        function mix(x, y, z) { return (x * y + z) / (y + 1); }
        const o = {x:0};
        let s = 0;
        for (let i = 0; i < n; i++) {
            o.x = mix(i, 2, i + 3);
            s += o.x;
        }
        return s;
    })"""),
    "closure": (100_000, """(function(n) {
        function make(k) { return x => x * k + 1; }
        const fs = [make(2), make(7)], o = {x:0};
        let s = 0;
        for (let i = 0; i < n; i++) {
            o.x = fs[i & 1](i);
            s += o.x;
        }
        return s;
    })"""),
}

COUNTERS = ("slot_hits", "json_parses", "json_strings", "string_calls", "regexp_calls",
            "inline_sites", "inline_hits")
REQUIRED = {
    "keys": ("slot_hits",), "compound": ("slot_hits",),
    "json": ("json_parses", "json_strings"), "string": ("string_calls",),
    "regex": ("regexp_calls",), "test": ("regexp_calls",),
    "function": ("inline_hits",), "closure": ("inline_hits",),
}


def sample(binary, mode, path, n, expected, env, extended):
    if mode in TIERS:
        env = dict(env, WUSTITE_NUMBER_BACKEND=mode)
    output = subprocess.check_output(
        [binary, "jit", path, str(n)], env=env, text=True, timeout=60
    )
    fields = dict(re.findall(r"(\w+)=(\[[^\]]+\]|\S+)", output))
    hits = json.loads(fields["iterations"])
    mixed = int(fields.get("mixed_iterations", 0))
    sites = int(fields.get("mixed_expressions", 0))
    if output.count("loop=") != 1 or fields["result"] != expected:
        raise ValueError(f"{mode} expected {expected}, got {output}")
    number = int(fields.get("number_iterations", 0))
    if mode != "previous":
        if path.stem == "function":
            if not (0.99 * n < number <= n and sum(hits) == number and int(fields["inline_sites"])):
                raise ValueError(f"{mode} lost composed Number lowering: {output}")
        elif not (0.99 * n < mixed <= n and sum(hits) == mixed and sites):
            raise ValueError(f"{mode} mixed coverage dropped: {output}")
    if mode in TIERS and hits[TIERS.index(mode)] != sum(hits):
        raise ValueError(f"incorrect tier for {mode}: {output}")
    row = [int(fields["call_ns"]), *hits, mixed, sites, int(fields.get("side_exits", 0))]
    if extended:
        if mode != "previous" and mixed and any(int(fields[key]) < mixed for key in REQUIRED[path.stem]):
            raise ValueError(f"{mode} missed fast path: {output}")
        row.extend(int(fields.get(key, 0)) for key in COUNTERS)
        row.append(number)
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("previous", "adaptive", "pinned"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--rounds", type=int, default=10)
    parser.add_argument("--extended", action="store_true",
                        help="check slot, intrinsic and inline hits in the extended suite")
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    env = os.environ.copy()
    for key in ("WUSTITE_NUMBER_BACKEND", "NODE_OPTIONS", "WUSTITE_NO_INLINE"):
        env.pop(key, None)
    modes = ["previous", "adaptive", *TIERS]
    writer = csv.writer(sys.stdout, lineterminator="\n")
    extra = (*COUNTERS, "number_iterations") if args.extended else ()
    writer.writerow(["case", "n", "round", "mode", "result", "call_ns", *TIERS,
                     "mixed_iterations", "mixed_expressions", "side_exits", *extra])
    with tempfile.TemporaryDirectory() as tmp:
        cases = CASES | EXTENDED if args.extended else CASES
        for case, (n, source) in cases.items():
            path = Path(tmp) / f"{case}.js"
            path.write_text(source)
            expected = subprocess.check_output(
                ["node", "-e", f"console.log({source}({n}))"], env=env, text=True, timeout=60
            ).strip()
            times = {mode: [] for mode in modes}
            for r in range(args.rounds):
                offset = r % len(modes)
                for mode in modes[offset:] + modes[:offset]:
                    binary = args.pinned if mode in TIERS else getattr(args, mode)
                    row = sample(binary.resolve(), mode, path, n, expected, env, args.extended)
                    writer.writerow([case, n, r, mode, expected, *row])
                    times[mode].append(row[0])
            print(case, " ".join(f"{mode}={statistics.median(t)/1e6:.3f}ms"
                                 for mode, t in times.items()), file=sys.stderr)


if __name__ == "__main__":
    main()
