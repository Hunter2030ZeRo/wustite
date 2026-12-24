# Mixed loop coverage and timing on Linux x86-64

The [driver](../benches/compare_mixed.py) runs one JavaScript function in
each fresh process and compares the result with Node.js 26.15.1. It rotates
the five configurations over ten rounds per workload. The example's
`call_ns` includes setup inside the function, warmup, compilation and
execution. It excludes process startup and source loading. Node supplies
the reference result only.

The previous adaptive build uses `95c9db56`. The adaptive and pinned builds
use `ebd14592`. All were built with rustc 1.100.1, release optimization,
LTO disabled and 16 codegen units. Measurements used logical CPU 2 on an
Intel Core Ultra 9 185H. Timings are medians in milliseconds.
[Raw observations](measurements/jit-mixed-cpu2.csv) include tier counts,
completed mixed iterations, emitted expression sites and side exits.
The previous build has no mixed counters. Its missing fields are recorded
as zero.

| Workload | Iterations | Previous | Adaptive | SnakeDance | Graviton | Inferno | Previous / adaptive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Dynamic keys | 100000 | 69.023 | 27.630 | 28.837 | 29.019 | 28.980 | 2.50× |
| Compound assignment | 100000 | 62.554 | 26.985 | 27.856 | 27.447 | 27.326 | 2.32× |
| JSON | 4096 | 107.867 | 108.527 | 109.246 | 109.311 | 109.187 | 0.99× |
| RegExp | 16384 | 68.759 | 68.520 | 68.631 | 68.690 | 68.309 | 1.00× |

The previous build recorded zero native iterations in every sample.
All new builds completed 99,993 mixed iterations for each property loop,
4,090 for JSON and 16,378 for RegExp, with no side exits. The adaptive
runs stayed on SnakeDance. The other three columns explicitly select
each backend using the benchmark feature. There is no clear advantage
to forcing an upper tier here. The adaptive medians for JSON and RegExp
changed by less than 1% and their observed ranges overlap the previous
build's ranges. Individual samples contain outliers, particularly in
compound assignment and JSON.

The adaptive example executable grew from 13,504,304 to 13,782,032 bytes
(+2.06%). This measures the complete benchmark executable with the stated
build settings. It does not measure WusRT or the generated JIT pages.

The key workload updates 128 different properties. Compound assignment
alternates between two keys. The other two workloads parse and serialize
objects or use a regular expression with capture groups. The
[mixed path](snakedance.md#counted-loops-with-javascript-effects)
handles loop control and the mask on the index in all four cases. The
VM still runs JSON and RegExp operations. These timings are for the
whole function and cannot isolate the cost of the generated arithmetic.

## Reproduction

Run from the repository root on a Linux x86-64 host with Node and Python 3.
Use an available logical CPU in place of 2 if needed. The commands leave
the executables and previous source tree in a temporary directory.

```sh
set -eu
out=$(mktemp -d)
mkdir "$out/previous"
git archive 95c9db56 | tar -x -C "$out/previous"
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
export CARGO_TARGET_DIR="$out/target"
build_example() {
    cargo build --release --locked -p boa_engine --example inferno_aot --features "$1"
    cp "$CARGO_TARGET_DIR/release/examples/inferno_aot" "$out/$2"
}
(cd "$out/previous" && build_example inferno-aot baseline)
build_example inferno-aot adaptive
build_example inferno-aot,jit-number-bench pinned
taskset -c 2 python3 benches/compare_mixed.py \
    "$out/baseline" "$out/adaptive" "$out/pinned" > "$out/observations.csv"
```

## Property cache, intrinsics and inline calls

The [extended measurements](measurements/jit-intrinsics-cpu2.csv) use
`f0cbbd47` for the previous adaptive build and `a5392e99` for the new
builds. The previous build already compiled mixed loop control. The same
CPU, toolchain, release settings and ten-round rotation described above
were used. Times include JIT compilation and the first call to a leaf.
Each row reports medians in milliseconds, with higher speedup ratios
favoring the new adaptive build.

| Workload | Iterations | Previous | Adaptive | SnakeDance | Graviton | Inferno | Previous / adaptive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 128 computed keys | 100000 | 27.786 | 26.405 | 27.952 | 27.885 | 27.959 | 1.05× |
| Compound assignment | 100000 | 26.741 | 22.571 | 23.152 | 23.049 | 23.058 | 1.18× |
| JSON round trip | 4096 | 108.298 | 17.515 | 17.307 | 17.249 | 17.049 | 6.18× |
| RegExp exec with captures | 16384 | 68.621 | 65.628 | 66.931 | 67.246 | 67.113 | 1.05× |
| String slice, charCodeAt, includes | 32768 | 73.286 | 35.408 | 27.518 | 32.388 | 31.298 | 2.07× |
| RegExp test | 32768 | 79.244 | 21.174 | 21.655 | 21.232 | 21.142 | 3.74× |
| Three-argument function | 100000 | 53.743 | 21.706 | 22.303 | 22.264 | 22.220 | 2.48× |
| Alternating closures | 100000 | 51.920 | 25.078 | 25.419 | 25.245 | 25.352 | 2.07× |

All 400 results matched Node. Each adaptive run stayed on SnakeDance.
The pinned columns verify code execution on each backend independently.
Counts for new counters absent in the previous build are recorded as zero.
Each new JSON run completed 4,090 paired parse and stringify operations
via the guarded helpers. The regular expression test can skip making a
match array. The exec workload still builds the match and its captures.
Each new function and closure sample recorded one learning exit followed
by 99,992 completed inline calls. Each closure uses the same code with
a different environment.

The property ratios include changes to number addition and short-circuit
branches. They do not isolate the cache's benefit. The 128-key case
showed little change in the pinned configurations. String timings varied
substantially, ranging from 50.26 to 121.80 ms for the previous build and
26.32 to 60.29 ms for adaptive. These samples do not establish a ranking
between tiers. The adaptive example grew from 13,782,032 to 13,795,384
bytes (+0.10%). This is the size of the JIT benchmark executable.

For reproduction, use the commands above with `git archive f0cbbd47`
and the new source at `a5392e99`. Run the current driver with `--extended`
after building the three executables.

```sh
taskset -c 2 python3 benches/compare_mixed.py --extended \
    "$out/baseline" "$out/adaptive" "$out/pinned" > "$out/extended.csv"
```
