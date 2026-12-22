# Measuring SnakeDance, Graviton and Inferno

Compare the previous engine at `792b4d49` (SnakeDance, Cranelift and LLVM)
with `ebacf19b` (SnakeDance, Graviton and Inferno). Use separate checkouts.
In current builds the old feature names select the new backends.

## Method

The host was an Intel Core Ultra 9 185H running Linux x86-64 with Rust
1.100.1. The old engine used Cranelift 0.137.5 and libLLVM.so.23.1.
Each configuration ran in its own process with affinity to logical CPU 2.
The driver rotated the starting configuration over five rounds. Each
reported metric is the median of the five within-round sums across cases.
Shorter times are better. Process launch and parsing are outside the timers.
CPU frequency and competing system activity were uncontrolled. These small
loop workloads give no estimate of application speed or ECMAScript coverage.

- **Pinned** uses `js_workloads` to compile directly at a selected Number
  tier. Compilation includes planning and executable setup. The first case
  pays any lazy initialization. Warm time sums case medians over 31 samples
  each, or 11 for the larger script cases. The 12 native cases include
  numeric transforms, arrays, fields, prototypes and inlined calls.
  `strings/concat` is a separate interpreter control and stays in the CSV.
- **Automatic** uses the same driver with different maximum tiers.
  The cases are an empty counter, alternating branch, exponential moving
  average, field reads and an inlined callback. Each runs 21 times with
  one million loop iterations per call. The total includes compilation,
  guard checks and promotion over 105 million iterations. Warm time sums
  the case medians of the last 11 calls. Each case gets its own context
  and an untimed interpreter reference call before the first timed call.
- **Expanded** uses masking, shifts, Uint16Array, Uint32Array and strict
  comparison. With 16,384 iterations per call, the previous engine stays
  in the interpreter. The new engine reaches Graviton. **Expanded-hot**
  repeats these cases at one million iterations per call with three
  different caps on the new engine to measure the effect of each promotion.

Every timed return value must match the interpreter bit for bit. The runner
also checks cross-build checksums and the active tiers. Native cases require
at least 99% committed native iterations and zero bailouts. For automatic
runs the script requires exactly one region decode and one reuse for each
promotion. The `t1_iters`, `t2_iters` and `t3_iters` columns record work
actually committed by each tier. The pinned counters cover the timed warm
samples, while automatic counters include the first timed call.

## Initial results and register copies

[Initial CSVs](measurements/jit-linux-x86_64-initial) compare `792b4d49`
and `e0335f36`, before changing scalar register copies. The three-tier
total on the common loops rose from 185.60 to 273.45 ms. In particular,
the moving average, field reads and callback all regressed.
Graviton and Inferno still had substantially lower direct compile costs
(0.38 and 0.43 ms versus 9.36 and 105.09 ms).

The shared emitter now uses MOVAPD for copies between XMM registers.
Only the low lane is live, so there is no need to preserve the upper
lane from the previous destination. Memory loads stay scalar.
The initial series predates the extra hot cases and the pinned
old SnakeDance control.

## Reproducing the measurements

Run from the repository root on Linux x86-64. The earlier build requires
the LLVM C API available as `libLLVM.so`. Pick an available logical CPU
and keep the machine idle. The test uses separate build trees and puts
the same automatic-promotion driver into both.

```bash
set -euo pipefail
work=$(mktemp -d)
mkdir "$work"/{before,after,bin}
git archive 792b4d49 | tar -x -C "$work/before"
git archive ebacf19b | tar -x -C "$work/after"
for tree in before after; do
    cp core/engine/examples/jit_tiers.rs "$work/$tree/core/engine/examples/"
done
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
build_tier() (
    cd "$work/$1"
    export CARGO_TARGET_DIR="$PWD/target"
    cargo build --locked --release -p boa_engine --features "$2" --example "$3"
    cp "target/release/examples/$3" "$work/bin/$4"
)
build_tier before jit-number-bench js_workloads old-number
build_tier before jit-cranelift jit_tiers jit-cranelift
build_tier before jit-llvm jit_tiers jit-llvm
build_tier after snakedance jit_tiers snakedance
build_tier after jit-graviton jit_tiers jit-graviton
build_tier after jit-inferno jit_tiers jit-inferno
build_tier after jit-number-bench js_workloads jit-number-bench
taskset -c 2 python3 benches/compare_tiers.py --binaries "$work/bin" "$work/results"
```

To summarize the recorded nanosecond totals without rebuilding, run
`python3 benches/compare_tiers.py docs/measurements/jit-linux-x86_64`.
