# Fixed versus adaptive JIT promotion

[Adaptive promotion](snakedance.md#adaptive-promotion) reduced the median
total for this mix of loop workloads from **574.81 to 546.15 ms** (4.99%).
The main gains came from reaching Inferno earlier on the empty counter and
two typed array loops. Warm calls across the whole mix changed by only 0.02%.

## Results

Each row reports milliseconds. The first two timing columns include compilation
and handoffs. The final two columns count time spent compiling within those totals.
The [raw CSV](measurements/jit-linux-x86_64/promotion.csv) includes every sample.

| Suite | Fixed total | Adaptive total | Time saved | Fixed compilation | Adaptive compilation |
| --- | ---: | ---: | ---: | ---: | ---: |
| Common, long | 143.740 | 137.908 | 4.06% | 0.376 | 0.332 |
| Expanded, long | 418.438 | 394.883 | 5.63% | 0.357 | 0.327 |
| Expanded, short | 8.289 | 8.106 | 2.20% | 0.153 | 0.150 |
| Common, tiny calls | 4.764 | 4.686 | 1.64% | 0.142 | 0.111 |
| All workloads | 574.810 | 546.151 | 4.99% | 1.009 | 0.918 |

The median sum of first-call times fell from 30.596 to 27.529 ms (10.03%).
The median sum of warm times was 25.622 versus 25.617 ms. The overall
adaptive total was lower in all eight rounds. The tiny-call suite improved
in six of eight rounds with overlapping ranges. Its first-call time rose
from 0.163 to 0.167 ms.

### Where the gains came from

| Long loop | Fixed total (ms) | Adaptive total (ms) | Time saved |
| --- | ---: | ---: | ---: |
| Empty counter | 5.808 | 0.193 | 96.68% |
| Uint16Array reads | 62.202 | 50.608 | 18.64% |
| Uint32Array reads | 61.704 | 50.621 | 17.96% |

In all 24 direct promotions SnakeDance committed 131,072 iterations before
Inferno took over. Each recorded one region decode, zero Graviton compilation
time, zero Graviton iterations and one Inferno plan reuse. The fixed policy
reached Graviton after 262,144 iterations on these loops and spent another
8.39 million iterations there. Inferno can collapse the empty loop and
cache array bases. Both policies eventually used the same final tier.

Excluding these three cases, the seven remaining long loops took 431.720 ms
with fixed scheduling and 431.416 ms with adaptive scheduling. Adaptive won
four of eight rounds, so the 0.07% difference is inconclusive. Individual
medians regressed slightly on the branch (0.67%) and callback (0.77%).
The shorter expanded loops reached Graviton under both policies. All five
tiny-call cases stayed in SnakeDance with adaptive scheduling and reached
Graviton under fixed scheduling.

## Method and reproduction

Use the same Linux x86-64 release binary for both policies. The driver
selects the original thresholds with `--fixed` before profiling begins.
Both modes share the bytecode, initial interpreter admission, JIT compilers
and native guards. The results include the scheduler's bookkeeping.
This experiment compares the two policies together with their chosen
promotion paths. It does not isolate the independent cost of the scheduler.

The test used Rust 1.100.1 on an Intel Core Ultra 9 185H, pinned to logical
CPU 2. Each suite ran eight rounds with alternating policy order and fresh
processes. Frequency and competing system activity were uncontrolled.
There are five cases per suite. Common covers a counter, a branch, a moving
average, field access and an inlined call. Expanded covers bit masking,
shifts, two typed arrays and a strict comparison. Long cases use 21 calls
of one million iterations. Short cases use 21 calls of 16,384 iterations.
Tiny cases use 640 calls of 512 iterations.

Every timed call must match the untimed interpreter reference bit for bit.
The Python runner verifies checksums across processes, one region decode
per case, expected tier work and reuse, zero bailouts and at least 99%
native execution. All 320 case records passed. The harness excludes process
startup, parsing and reference execution. Warm time is the median of the
last 11 calls. The report sums case metrics within each round and then
takes medians. The long workloads dominate the overall total. This mix
does not predict application performance.

```bash
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
cargo build --locked --release -p boa_engine --features jit-inferno --example jit_tiers
taskset -c 2 python3 benches/compare_promotion.py --binary target/release/examples/jit_tiers promotion.csv
python3 benches/compare_promotion.py docs/measurements/jit-linux-x86_64/promotion.csv
```
