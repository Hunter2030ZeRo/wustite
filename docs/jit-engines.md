# Comparing Wustite, V8, JavaScriptCore and SpiderMonkey

See the [process memory comparison](process-memory.md) for separate shell,
runtime and OpenTerMu measurements.

See the [follow-up comparison after Inferno reduction optimization](jit-reductions.md)
for the newer results and a rerun of this baseline.

The [shared JavaScript driver](../core/engine/examples/jit_library.js) calls
six exports of [simple-statistics 7.8.8](jit-library.md). It uses the same
unmodified UMD bundle and 16,384-element inputs on each engine. This is
a comparison of selected numeric loops on one Linux machine. It leaves
out process launch, library loading, array construction and result reporting.

## Results

Wustite had the lowest total first-call time among the four engines in
both runs. After warmup V8 had the lowest total. On CPU 2, Wustite took
8.24 times as long as V8, 7.14 times as long as JavaScriptCore and 3.99
times as long as SpiderMonkey. The result covers these six functions
and inputs, including the JavaScript code that calls them.

### Warm time per call on CPU 2, µs

| Export | Wustite adaptive | V8 | JavaScriptCore | SpiderMonkey | Wustite / V8 |
| --- | ---: | ---: | ---: | ---: | ---: |
| sumSimple | 164.615 | 14.363 | 14.375 | 18.497 | 11.46× |
| sum | 284.765 | 23.056 | 24.062 | 72.765 | 12.35× |
| rootMeanSquare | 120.326 | 14.351 | 14.375 | 18.719 | 8.38× |
| max | 97.259 | 11.883 | 19.375 | 41.813 | 8.18× |
| min | 97.796 | 12.033 | 18.438 | 27.313 | 8.13× |
| product | 35.806 | 21.473 | 21.562 | 21.580 | 1.67× |
| Sum of medians | 800.567 | 97.159 | 112.188 | 200.687 | 8.24× |

The two summation functions account for 59% of the warm time difference
between Wustite and V8. They are good candidates for profiling next.
The timing data alone cannot identify which operations caused the gap.

### Sum of six function medians, µs

| Engine or pinned tier | First, CPU 2 | First, default affinity | Warm, CPU 2 | Warm, default affinity |
| --- | ---: | ---: | ---: | ---: |
| Wustite adaptive | 1393.951 | 1428.408 | 800.567 | 799.981 |
| V8 | 7534.490 | 3247.466 | 97.159 | 97.328 |
| JavaScriptCore | 3720.000 | 2700.000 | 112.188 | 112.188 |
| SpiderMonkey | 3966.064 | 2218.994 | 200.687 | 201.054 |
| SnakeDance | 1429.176 | 1474.232 | 874.900 | 874.825 |
| Graviton | 1302.162 | 1389.354 | 747.561 | 748.039 |
| Inferno | 1363.202 | 1405.701 | 798.631 | 800.099 |

All 588 engine/function/round records matched the interpreter's result
bits. All Wustite loops ran without bailouts. Each adaptive run reached
Inferno in every function. Graviton had the lowest warm total of the
pinned tiers. Inferno was faster on `sum` and `product` than Graviton.
The raw results include all batch times and Wustite iteration counts for
[CPU 2](measurements/jit-engines-cpu2.csv) and
[default affinity](measurements/jit-engines-default.csv).

## Environment

- Intel Core Ultra 9 185H, Linux x86-64, kernel 7.3.9-1-cachyos.
- Wustite `6858c2c2`, Rust 1.100.1, release with 16 codegen units and LTO disabled.
- V8 14.6.202.34-node.58 in Node.js 26.15.0.
- JavaScriptCore in the WebKitGTK 6.0 `jsc` shell, package 2.54.5-1.
- SpiderMonkey 140.17.0 in the Arch Linux `js140` shell, package 140.17.0-3.

The primary run pins each process and its threads to logical CPU 2, as in
the [earlier Wustite measurements](jit-library.md). The second run inherits
the normal CPU affinity (0–21) to let background compiler threads run on
other CPUs. Scheduling and frequency can also differ between these runs.

## Protocol

Each round launches seven fresh processes sequentially, rotating the
starting engine by one place. The four engine configurations use their
usual tiering. Three more processes pin Wustite's Number compiler to
SnakeDance, Graviton or Inferno. Each process loads the library once.
Node uses its CommonJS exports. The other hosts use the global `ss` object.

1. Time the first call to each function. This includes work deferred
   until invocation, such as compilation, and may benefit from earlier
   functions in the same process.
2. Warm up with 64 calls and then record 11 batches of 64 calls each.
   Each timed batch includes JavaScript dispatch and a result write into
   a preallocated Float64Array. The driver checks every result against
   the first call outside the timed section.
3. Check each export's first result bits against the previous interpreter
   reference. For Wustite, also check the exported function's loop counters,
   at least 99% native execution, no bailouts and the selected pinned tier.
   The other engines expose timings here, without tier instrumentation.
4. Divide the median batch time by 64. For each function take the median
   of seven processes. Add those six values with equal weight for the total.

Wustite uses a monotonic Rust clock exposed to JavaScript. The other
hosts use `performance.now()`. The JavaScriptCore clock advanced in
roughly 20 µs steps on this machine. Batching reduces timer granularity
effects on warm measurements. First-call times are more sensitive to
clock resolution and scheduler noise. The earlier Rust-only harness
used fewer calls, a different call boundary and interpreter warmup.

## Reproduction

Use Linux x86-64 with Python 3, Node.js, WebKitGTK's `jsc` and the
SpiderMonkey shell. Supply absolute shell paths when they are outside
PATH. The checked-in bundle makes the benchmark itself usable offline.

```sh
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
work=$(mktemp -d)
cargo build --release --locked -p boa_engine --features jit-inferno --example jit_library
cp target/release/examples/jit_library "$work/adaptive"
cargo build --release --locked -p boa_engine --features jit-number-bench --example jit_library
cp target/release/examples/jit_library "$work/pinned"
taskset -c 2 python3 benches/compare_engines.py "$work/adaptive" \
  --pinned "$work/pinned" --node node --jsc /usr/lib/webkitgtk-6.0/jsc \
  --js js140 --raw "$work/cpu2.csv"
python3 benches/compare_engines.py "$work/adaptive" \
  --pinned "$work/pinned" --node node --jsc /usr/lib/webkitgtk-6.0/jsc \
  --js js140 --raw "$work/default.csv"
```

The [runner](../benches/compare_engines.py) prints summary times in
microseconds and writes raw times in nanoseconds. Each `batch_*_ns` field
covers 64 calls. `warm_ns` is per call. The JIT counters include the first
call and warmup. Omit `--pinned` to compare just the four engines over
four rounds.
