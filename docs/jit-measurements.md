# Measuring SnakeDance, Graviton and Inferno

Compare the previous engine at `792b4d49` (SnakeDance, Cranelift and LLVM)
with `ebacf19b` (SnakeDance, Graviton and Inferno). Use separate checkouts.
In current builds the old feature names select the new backends.

## Results

[Raw runs](measurements/jit-linux-x86_64) contain all 640 case results,
including the fallback control. Times below are in milliseconds.

### Individual Number backends

| Tier | Compiler            | Compile |  Warm | Warm range across rounds |
| ---- | ------------------- | ------: | ----: | -----------------------: |
| 1    | Previous SnakeDance |   0.375 | 2.962 |              2.942–2.990 |
| 1    | Current SnakeDance  |   0.414 | 2.074 |              2.045–2.157 |
| 2    | Cranelift           |  10.116 | 2.000 |              1.957–2.025 |
| 2    | Graviton            |   0.428 | 1.974 |              1.963–2.129 |
| 3    | LLVM                | 110.665 | 2.057 |              2.019–2.744 |
| 3    | Inferno             |   0.477 | 1.761 |              1.750–1.927 |

SnakeDance spent 10.3% more time compiling and 30.0% less time in warm
calls. Graviton cut direct compilation time by 95.8% versus Cranelift.
Their warm medians differed by 1.3% and their observed ranges overlap.
Inferno cut compilation time by 99.6% and warm time by 14.4% versus LLVM.
The largest warm gain for Inferno was on property access (0.655 to
0.431 ms), while the dot product regressed (0.051 to 0.058 ms).

All configurations returned the same value on the string concatenation
control with zero committed native iterations. The previous builds recorded
zero bailouts. Each new process recorded 13. Signed variable remainder
made this loop eligible for compilation, but its string array failed the
numeric guard. This incurs extra work and remains a fallback case.

### Automatic promotion on common loops

| Highest tier       |  Total | Total range across rounds |  Warm | Total excluding empty counter |
| ------------------ | -----: | ------------------------: | ----: | ----------------------------: |
| Current SnakeDance | 151.58 |             150.85–152.66 | 7.266 |                        137.59 |
| Cranelift          | 160.02 |             159.12–161.65 | 7.280 |                        140.73 |
| Graviton           | 150.69 |             149.47–151.39 | 7.164 |                        136.55 |
| LLVM               | 181.80 |             180.83–184.04 | 6.271 |                        161.42 |
| Inferno            | 142.86 |             141.79–143.68 | 6.425 |                        136.99 |

The Graviton configuration reduced total time by 5.8% versus the Cranelift
configuration. With all tiers active, total time fell 21.4% versus the old
stack. Within that total, measured compilation across the three tiers fell
from 38.58 to 0.39 ms. The new stack took 2.4% longer on warm calls.
The branch case alone rose from 0.918 to 1.525 ms warm.

Inferno can collapse the empty counter. Excluding that case still gives
a 15.1% total time reduction versus the previous three tiers, but warm
time grew from 5.833 to 6.423 ms. On those four loops adding Inferno to
Graviton made little difference to the total. The measurements do not
establish a universal steady-state speedup.

### Newly supported loops

| Input                  | Highest tier reached |  Total | Total range across rounds |   Warm |
| ---------------------- | -------------------- | -----: | ------------------------: | -----: |
| Short, previous engine | Interpreter          | 199.44 |             199.13–449.85 |  9.461 |
| Short, current engine  | Graviton             |   8.38 |                 8.29–8.45 |  0.381 |
| Long, current engine   | SnakeDance           | 476.65 |             473.28–651.98 | 22.556 |
| Long, current engine   | Graviton             | 452.33 |             449.32–483.90 | 21.306 |
| Long, current engine   | Inferno              | 418.29 |             417.08–418.94 | 18.669 |

The 23.8× short-loop speedup measures expanded native coverage. Inferno
ran zero iterations in that comparison. On the long inputs Graviton
reduced total time by 5.1% relative to SnakeDance alone. Adding Inferno
reduced it by another 7.5%, mostly on the two typed array reads. The
combined reduction versus SnakeDance was 12.2%. The masking case stayed
near 153 ms at every cap. Outlying rounds remain in the raw data.

All five common and five long expanded cases in the current three-tier
build recorded one region decode, one reuse by Graviton and one by Inferno
per case per round. All committed over 99% of iterations to native code
without bailouts.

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

The shared encoder uses MOVAPD for copies between XMM registers.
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
    git show d4be5257:core/engine/examples/jit_tiers.rs > "$work/$tree/core/engine/examples/jit_tiers.rs"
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
