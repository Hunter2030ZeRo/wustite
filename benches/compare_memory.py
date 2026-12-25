"""Compare whole-process memory of JS shells and runtimes on Linux."""

import argparse
import csv
import os
from pathlib import Path
import select
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
LIBRARY = ROOT / "core/engine/tests/assets/simple-statistics/simple-statistics.min.js"
RUNTIMES = ("wusrt_before", "wusrt", "node", "bun")
METRICS = ("rss", "pss", "uss", "pss_anon", "pss_file", "pss_shmem", "swap_pss", "peak_rss",
           "unnamed_rx_rss")


def unnamed_rx(proc):
    # Wustite uses private anonymous RX pages. Other hosts may use named
    # mappings, dual mappings or executable files instead.
    total = 0
    selected = False
    with (proc / "smaps").open(errors="replace") as maps:
        for line in maps:
            if line.startswith("Rss:") and selected:
                total += int(line.split()[1])
            elif "-" in line.split(" ", 1)[0]:
                fields = line.split()
                selected = len(fields) == 5 and fields[1] == "r-xp" and fields[4] == "0"
    return total


def memory(pid):
    """KiB for the main process, including every thread. HWM resets at exec."""
    proc = Path("/proc") / str(pid)
    fields = {}
    for file in ("smaps_rollup", "status"):
        for line in (proc / file).read_text().splitlines():
            if line.endswith(" kB"):
                fields[line.split(":")[0]] = int(line.split()[1])
    # Kernel RSS counters can be approximate. A peak cannot be below a
    # resident set we actually observed by walking the page tables.
    return (fields["Rss"], fields["Pss"], fields["Private_Clean"] + fields["Private_Dirty"],
            fields["Pss_Anon"], fields["Pss_File"], fields["Pss_Shmem"], fields["SwapPss"],
            max(fields["VmHWM"], fields["Rss"]), unnamed_rx(proc))


def object_setup(count, wide=False):
    extra = ", z: i + 3, w: i + 4" if wide else ""
    return f"""
        const a = globalThis.keep = [];
        for (let i = 0; i < {count}; i++) a.push({{id: i, x: i + 1, y: i * 2{extra}}});
    """


def objects(count, wide=False):
    return object_setup(count, wide) + """
        let check = 0;
        for (let i = 0; i < a.length; i++) check += a[i].x + a[i].y - a[i].id;
    """, count ** 2


def phase_cases():
    # The optional third tuple member runs before the workload clock.
    # Launch-to-result and process memory still include this setup.
    records = object_setup(100000)
    data = "const bytes = globalThis.keep = new Uint8Array(16 * 1024 * 1024);"
    return {
        "objects-build": (records + """
            const check = a.length + a[0].x + a[99999].y + a[99999].id;
        """, 100000 + 1 + 2 * 99999 + 99999),
        "objects-read": ("""
            let check = 0;
            for (let i = 0; i < a.length; i++) check += a[i].x + a[i].y - a[i].id;
        """, 100000 ** 2, records),
        "typed-alloc": (data + "const check = bytes.length + bytes[0];", 16 * 1024 * 1024),
        "typed-fill": ("""
            bytes.fill(37);
            const check = bytes[0] + bytes[bytes.length - 1];
        """, 74, data),
        # More loads than the page walk so millisecond timers can resolve
        # interpreter costs without changing allocation or fill work.
        "typed-scan": ("""
            let check = 0;
            for (let i = 0; i < bytes.length; i += 64) check += bytes[i];
        """, 262144 * 37, data + "bytes.fill(37);"),
        "typed-read": ("""
            let check = 0;
            for (let i = 0; i < bytes.length; i += 4096) check += bytes[i];
        """, 4096 * 37, data + "bytes.fill(37);"),
    }


def cases():
    # Vary the literal to keep the code and function identities distinct.
    funcs = ",\n".join(
        f"function(n) {{ let s = {k}; for (let i = 0; i < n; i++) s += i; return s; }}"
        for k in range(128)
    )
    json_text = """
        const text = '[' +
                '{"id":42,"label":"sample","ok":true},'.repeat(19999) +
                '{"id":42,"label":"sample","ok":true}]';
    """
    parsed = json_text + """
        const rows = JSON.parse(text);
        globalThis.keep = [text, rows];
    """
    # Force the UMD library's global path in CommonJS hosts as well.
    library = "(function(exports,module,define){\n" + LIBRARY.read_text() + "\n}).call(globalThis);"
    return {
        "empty": ("globalThis.keep = 0; const check = 0;", 0),
        "functions": (f"""
            const fs = globalThis.keep = [{funcs}];
            let check = 0;
            for (let i = 0; i < fs.length; i++) check += fs[i](16384);
        """, 128 * (16384 * 16383 // 2) + sum(range(128))),
        "statistics": (library + """
            const a = globalThis.keep = [];
            for (let i = 0; i < 16384; i++) a.push(i & 255);
            let check = 0;
            for (let i = 0; i < 32; i++) check += globalThis.ss.sumSimple(a);
        """, 32 * 64 * sum(range(256))),
        "objects10k": objects(10000),
        "objects": objects(100000),
        "objects-wide": objects(100000, wide=True),
        "json-text": (json_text + """
            globalThis.keep = text;
            const check = text.length;
        """, 1 + 20000 * len('{"id":42,"label":"sample","ok":true},')),
        "json-parse": (parsed + """
            const check = rows.length + rows[0].id + rows[19999].label.length;
        """, 20000 + 42 + 6),
        "json": (parsed + """
            let check = 0;
            for (const row of rows) check += row.id + row.label.length + Number(row.ok);
        """, 20000 * 49),
        "json-batches": ("""
            const text = '[' + '{"id":42,"label":"sample","ok":true},'.repeat(9) +
                '{"id":42,"label":"sample","ok":true}]';
            let check = 0;
            for (let i = 0; i < 2000; i++) {
                const rows = JSON.parse(text);
                check += rows.length + rows[i % 10].id + rows[9].label.length;
            }
            globalThis.keep = text;
        """, 2000 * (10 + 42 + 6)),
        "typed": ("""
            const bytes = globalThis.keep = new Uint8Array(16 * 1024 * 1024);
            bytes.fill(37);
            let check = 0;
            for (let i = 0; i < bytes.length; i += 4096) check += bytes[i];
        """, 4096 * 37),
        "churn": ("""
            function batch(k) {
                const a = [];
                for (let i = 0; i < 10000; i++) a.push({id:i, x:i + k, y:i * 2});
                let s = 0;
                for (let i = 0; i < a.length; i++) s += a[i].x;
                return s;
            }
            let check = 0;
            for (let k = 0; k < 10; k++) check += batch(k);
            globalThis.keep = check;
        """, 10 * sum(range(10000)) + 10000 * sum(range(10))),
    }


def environment():
    env = os.environ.copy()
    for key in list(env):
        if key.startswith(("WUSTITE_", "JSC_", "BUN_JSC_")) or key in (
                "NODE_OPTIONS", "NODE_CHANNEL_FD", "NODE_COMPILE_CACHE", "BUN_OPTIONS"):
            del env[key]
    return env


def sample(name, command, script, source, expected, timing=False, setup=""):
    # The minimal Rust shell returns a single number. Check the result in
    # the guest before using that channel for the elapsed time.
    result = "check"
    if timing:
        source = f"""const startedAt = Date.now();
{source}
const elapsedMs = Date.now() - startedAt;
if (check !== {expected}) throw new Error("incorrect checksum");
"""
        result = "elapsedMs"
    if name in RUNTIMES:
        # No busy polling, inspector, external memory profiler or forced GC.
        end = f'setTimeout(() => {{}}, 350); console.log("ready " + {result});'
    elif name.startswith("wustite"):
        end = f"{result};"
    else:
        end = f'print("ready " + {result}); readline();'
    script.write_text(setup + source + "\n" + end + "\n")
    env = environment()
    start = time.perf_counter_ns()
    with subprocess.Popen([*command, script], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          cwd=script.parent, env=env) as proc:
        try:
            if not select.select([proc.stdout], [], [], 60)[0]:
                raise TimeoutError(f"{name} did not reach its checkpoint")
            marker = proc.stdout.readline().strip()
            ready_ns = time.perf_counter_ns() - start
            if timing:
                if not marker.startswith(b"ready ") or not marker[6:].isdigit():
                    raise ValueError(f"{name}: invalid time {marker!r}")
            elif marker != f"ready {expected}".encode():
                raise ValueError(f"{name}: expected {expected}, got {marker!r}")
            time.sleep(0.1)
            row = memory(proc.pid)
            tail, _ = proc.communicate(None if name in RUNTIMES else b"\n", timeout=5)
            if proc.returncode or tail.strip():
                raise RuntimeError(f"{name}: exit {proc.returncode}, unexpected output {tail!r}")
            return (*row, int(marker[6:]), ready_ns) if timing else row
        finally:
            if proc.poll() is None:
                proc.kill()


def compare(commands, rounds, workloads, script, timing):
    names = list(commands)
    writer = csv.writer(sys.stdout, lineterminator="\n")
    timings = ["work_ms", "ready_ns"] if timing else []
    writer.writerow(["case", "round", "host", "checksum", *(f"{m}_kib" for m in METRICS), *timings])
    for case, (source, expected, *setup) in workloads.items():
        samples = {name: [] for name in names}
        for r in range(rounds):
            k = r % len(names)
            for name in names[k:] + names[:k]:
                values = sample(name, commands[name], script, source, expected, timing, *setup)
                samples[name].append(values[1])
                writer.writerow([case, r + 1, name, expected, *values])
            sys.stdout.flush()
        print(case, "median PSS (MiB)", *(f"{n}={statistics.median(s)/1024:.2f}"
                                         for n, s in samples.items()), file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    hosts = ("wustite_before", "wustite_json", "wustite_fill", "wustite_cache",
             "wustite", "wustite_nojit",
             "v8", "jsc", "spidermonkey", *RUNTIMES)
    for host in hosts:
        parser.add_argument("--" + host.replace("_", "-"), dest=host, metavar="EXECUTABLE")
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--timing", action="store_true",
                        help="measure script time and launch through first verified result")
    workloads = cases()
    phases = phase_cases()
    parser.add_argument("--case", action="append", choices=list(workloads | phases))
    args = parser.parse_args()
    commands = {}
    for host in hosts:
        exe = getattr(args, host)
        if not exe:
            continue
        path = shutil.which(exe)
        if not path:
            parser.error(f"missing executable {exe}")
        commands[host] = [Path(path).absolute()] + (["run"] if host.startswith("wusrt") else [])
    if not commands or args.rounds < 1:
        parser.error("select one or more hosts and positive rounds")
    if "wustite" in commands and "wustite_nojit" in commands:
        if commands["wustite"][0].samefile(commands["wustite_nojit"][0]):
            parser.error("use separate JIT and interpreter builds")
    if args.case:
        workloads.update(phases)
        workloads = {key: workloads[key] for key in args.case}
    with tempfile.TemporaryDirectory() as directory:
        script = Path(directory) / "work.cjs"
        compare(commands, args.rounds, workloads, script, args.timing)


if __name__ == "__main__":
    main()
