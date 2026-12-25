# Process memory across JS engines and runtimes

These are the original measurements. See the [follow-up with timings](json-object-memory.md)
for direct JSON parsing, compact object storage and a fresh peer comparison.

Wustite had a small baseline on this Linux host. Retained objects and
temporary memory during JSON parsing were more significant than JIT
overhead on these inputs. The application results also depend on the
runtime, the TypeScript and module loaders and the native renderer.

## Standalone engines

Five launches per case and host, 250 [samples](measurements/memory-engines.csv).
Cells give **median PSS at the checkpoint / median peak RSS** in MiB.
PSS divides the cost of shared pages among processes. Peak RSS counts
the full resident pages at the process high-water mark. Compare the same
metric across columns.

| Case | Wustite | Wustite no JIT | V8 | JSC | SpiderMonkey |
| --- | ---: | ---: | ---: | ---: | ---: |
| empty | 6.9 / 9.1 | 6.6 / 8.9 | 14.5 / 17.1 | 36.9 / 49.5 | 11.4 / 16.0 |
| functions | 8.3 / 10.6 | 7.4 / 9.7 | 21.0 / 23.6 | 43.5 / 56.1 | 13.4 / 18.1 |
| statistics | 11.2 / 13.7 | 10.6 / 13.1 | 24.8 / 27.4 | 46.3 / 62.7 | 13.5 / 18.2 |
| objects10k | 9.6 / 11.9 | 9.1 / 11.4 | 20.8 / 23.3 | 42.2 / 56.7 | 14.0 / 18.6 |
| objects | 28.5 / 30.8 | 27.3 / 29.6 | 31.6 / 34.4 | 52.5 / 65.2 | 20.2 / 24.9 |
| json-text | 7.7 / 10.9 | 7.5 / 11.0 | 14.6 / 17.2 | 37.0 / 49.7 | 11.5 / 16.2 |
| json-parse | 15.7 / 64.7 | 15.5 / 64.4 | 17.2 / 19.8 | 37.6 / 51.9 | 14.6 / 19.2 |
| json | 15.4 / 64.9 | 14.8 / 64.6 | 21.3 / 23.8 | 44.5 / 58.7 | 16.2 / 20.8 |
| typed | 25.0 / 27.3 | 24.1 / 26.4 | 34.7 / 37.3 | 54.9 / 67.4 | 28.9 / 33.6 |
| churn | 10.1 / 12.4 | 9.7 / 12.0 | 28.1 / 30.9 | 51.2 / 66.8 | 19.6 / 24.2 |

- The JIT-enabled Wustite shell had the lowest checkpoint PSS of the
  four engines on eight of ten cases. SpiderMonkey used less for 100,000
  live objects and the parse-only JSON case. This comparison includes
  shell initialization, different library builds and different GC policies.
- Growing the live array from 10,000 to 100,000 records added 18.9 MiB
  of PSS for Wustite, 10.8 MiB for V8, 10.3 MiB for JSC and 6.2 MiB for
  SpiderMonkey. The small starting footprint masks this growth if only
  total usage is compared.
- Across these cases, enabling JIT and structure maps added 0.2–1.2 MiB
  to the median PSS relative to the control. With 128 distinct functions
  the difference was 0.91 MiB. The JIT shell had 512 KiB of unnamed RX
  pages, the control had zero. Larger working sets may have higher
  compiler memory costs.
- The parse-only case reached 64.7 MiB peak RSS and returned to 18.0 MiB
  RSS at the checkpoint. The control peaked at 64.4 MiB. Disabling JIT
  did not eliminate this spike.

## Runtimes

Six fresh processes per case and host, 180 [samples](measurements/memory-runtimes.csv).
Cells give median PSS at the checkpoint / median peak RSS, in MiB.

| Case | WusRT | Node.js | Bun |
| --- | ---: | ---: | ---: |
| empty | 17.0 / 19.6 | 20.1 / 51.2 | 13.3 / 15.8 |
| functions | 18.4 / 20.9 | 23.9 / 60.7 | 17.9 / 20.5 |
| statistics | 20.6 / 23.2 | 24.8 / 62.5 | 22.5 / 25.1 |
| objects10k | 18.6 / 21.1 | 24.9 / 62.2 | 19.2 / 21.7 |
| objects | 37.4 / 39.9 | 35.8 / 73.4 | 25.5 / 28.0 |
| json-text | 17.7 / 20.6 | 18.3 / 51.3 | 13.2 / 15.8 |
| json-parse | 24.6 / 74.8 | 23.4 / 55.1 | 16.6 / 19.2 |
| json | 23.3 / 74.1 | 26.4 / 65.7 | 21.6 / 24.1 |
| typed | 33.2 / 35.7 | 36.9 / 70.5 | 31.2 / 33.8 |
| churn | 19.4 / 21.9 | 27.1 / 64.7 | 24.1 / 26.6 |

The empty WusRT process fell between Bun and Node.js by PSS. With 128
functions the WusRT and Bun medians differed by 0.5 MiB. Retaining 100,000
objects changed the ordering. Increasing from 10,000 to 100,000 records
added 18.8 MiB of PSS for WusRT, 10.9 MiB for Node.js and 6.3 MiB for Bun.
These differences include backing arrays, allocation capacity and GC state.

### JSON peak

The source string alone is 740,001 ASCII characters. Retaining the parsed
records raised WusRT peak RSS from 20.6 to 74.8 MiB. At the checkpoint RSS
was 27.1 MiB. Traversing the rows gave a similar peak of 74.1 MiB, so the
full traversal is unnecessary to reproduce it. The parse-only control was
added after the other runtime cases and used the same six rotations.

In the original build, `Json::parse` checked syntax, constructed an
expression, built a script AST, emitted bytecode and executed it even
without a reviver. These process measurements cannot assign bytes to
each step.

## OpenTerMu

The [PTY driver](../benches/compare_opentermu_memory.py) ran the local
`src/index.ts` unchanged in a 100×28 terminal. It waited two seconds after
the initial home screen appeared and one second after each navigation to
the empty queue and lyrics view. It checked the visible text, rejected
child processes at the checkpoints and verified a clean quit. Six runs
per host alternated launch order, producing 36 [samples](measurements/memory-opentermu.csv).
Values are medians in MiB except for the full PSS range.

| Screen | Host | PSS | Range of PSS | Anonymous PSS | File PSS | RSS | Peak RSS |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| home | WusRT | 86.22 | 86.05–86.89 | 67.81 | 18.36 | 88.97 | 88.97 |
| home | Bun | 56.08 | 54.88–56.38 | 22.63 | 33.43 | 58.82 | 61.27 |
| queue | WusRT | 86.23 | 86.05–86.89 | 67.81 | 18.36 | 88.97 | 88.97 |
| queue | Bun | 55.80 | 55.14–56.11 | 22.19 | 33.62 | 58.55 | 61.27 |
| lyrics | WusRT | 86.35 | 86.24–86.95 | 67.97 | 18.36 | 89.10 | 89.10 |
| lyrics | Bun | 56.06 | 55.32–56.41 | 22.25 | 33.80 | 58.84 | 61.27 |

WusRT used 30.1 MiB more PSS than Bun on the home screen. Its anonymous
PSS was 45.2 MiB higher and file PSS was 15.1 MiB lower. Only 168 KiB
of its home RSS was in unnamed private RX mappings. This directs attention
to anonymous allocations, including data and runtime metadata. A heap
profile would be needed to identify their owners.

This covers local UI navigation without search, playback or mpv. A direct
`node src/index.ts` invocation failed to resolve the extensionless
`src/app` import. No Node.js application sample is reported.

## What the samples include

These are **process** measurements. They include the host, loaded code,
allocator slack, stacks, compiled code and data reachable from JavaScript.
They cannot measure the size of the live JS heap in isolation.

- The [common driver](../benches/compare_memory.py) creates a fresh process
  for each case, checks an independently computed integer result and rotates
  host order. It samples 100 ms after receiving the result. Shells wait on
  stdin, runtimes have a 350 ms timer pending. The empty case includes
  this handshake. The workload holds live data on `globalThis.keep`.
  The churn case retains only a checksum. No host receives a forced GC.
- RSS counts each mapped resident page in full. PSS apportions shared
  pages across mappings. USS here means private clean plus private dirty
  pages, including private file pages. The raw data includes anonymous,
  file and shared-memory PSS. Binaries on tmpfs may contribute to shared
  memory even when launched just once. PSS and USS depend on other
  processes using the same files. A different desktop session can change
  them appreciably.
- Each row comes from Linux `/proc/PID/smaps_rollup` in KiB. Peak RSS is
  the larger of the kernel's approximate `VmHWM` and the RSS observed at
  that checkpoint. It covers startup and work through the sample, excluding
  shutdown. The unnamed RX column sums RSS of private executable
  mappings without a pathname in `smaps`. Wustite installs
  native images this way and may retain recycled pages. Other engines
  can use named or dual mappings, so this column cannot rank JIT sizes.
- The functions case keeps 128 distinct functions, each summing 16,384 integers
  once. Statistics loads the vendored simple-statistics bundle and runs
  `sumSimple` 32 times on 16,384 numbers. The two object cases hold arrays of
  10,000 or 100,000 records with three numeric properties. JSON-text holds
  the input string. JSON-parse retains the string and parsed records. JSON
  also traverses all 20,000 records, each with a number, a string and a
  Boolean. Typed fills 16 MiB of `Uint8Array` and reads every 4 KiB page.
  Churn creates ten batches of 10,000 short-lived objects. A high reading after churn alone
  does not demonstrate a memory leak.

## Reproduction

Linux x86-64, Intel Core Ultra 9 185H, 4 KiB pages, rustc 1.100.1 and
Python 3.14.6. The engine and runtime code was at `99c054ed`, with the
benchmark tools added in `fd187ba1`. Builds use the workspace release settings.
The [Wustite shell](../core/engine/examples/memory_shell.rs)
uses a synchronous context with default engine features plus `jit`. The
control omits `jit`, including the structure-map feature it pulls in.
The WusRT build has its own default features, including JIT and bundled
internationalization. Build these packages individually to avoid Cargo
feature unification.

| Host | Build |
| --- | --- |
| V8 | Standalone d8 16.2.85, Linux x64 release canary |
| JavaScriptCore | WebKitGTK 6.0 jsc 2.54.6 |
| SpiderMonkey | Arch js140 140.17.0-3 |
| Node.js | 26.15.1 with V8 14.6.202.34-node.59 |
| Bun | 1.5.0 |
| OpenTerMu | b5669c8 with local dependencies |

The V8 and JavaScriptCore shell builds differ from those in the runtimes.
Subtracting one from the other would not isolate runtime overhead.

```sh
cargo build --locked --release -p wusrt
cargo build --locked --release -p boa_engine --features jit --example memory_shell
CARGO_TARGET_DIR=target/memory-control cargo build --locked --release -p boa_engine --example memory_shell
python3 -B benches/compare_memory.py --rounds 5 \
    --wustite target/release/examples/memory_shell \
    --wustite-nojit target/memory-control/release/examples/memory_shell \
    --v8 d8 --jsc /usr/lib/webkitgtk-6.0/jsc --spidermonkey js140 > engines.csv
python3 -B benches/compare_memory.py --rounds 6 \
    --wusrt target/release/wrt --node node --bun bun > runtimes.csv
python3 -B benches/compare_opentermu_memory.py /path/to/opentermu \
    --wusrt target/release/wrt --bun bun --rounds 6 > opentermu.csv
```
