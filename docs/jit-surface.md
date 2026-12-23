# JavaScript workloads across the three native tiers

On Linux x86-64 the shared structure map now feeds more JavaScript operations
to each of the three Number emitters. The [supported forms and
guards](snakedance.md#javascript-number-regions) limit when these paths run.
The emitter implementations remain separate. This comparison covers the
JIT paths only.

## Time per invocation

Times are microseconds. Each cell is the median of seven process medians
for 15 warm invocations. The first three columns select a tier on the old
engine. The next three select the same tiers after the changes. Auto uses
the current adaptive build. Lower is better.

| Workload | Old SD | Old G | Old I | SnakeDance | Graviton | Inferno | Auto |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| charCodeAt | 1,613.88 | 1,621.77 | 1,604.83 | 16.30 | 8.77 | 3.76 | 16.31 |
| charAt and equality | 1,905.67 | 1,897.63 | 1,906.87 | 19.07 | 11.49 | 5.85 | 18.98 |
| substring and equality | 1,997.03 | 1,978.31 | 1,974.81 | 22.15 | 12.64 | 5.82 | 22.18 |
| indexed concat length | 2,476.41 | 2,462.95 | 2,477.43 | 21.10 | 11.71 | 4.06 | 21.08 |
| dynamic key, two shapes | 863.79 | 866.52 | 861.47 | 38.34 | 36.34 | 33.47 | 37.62 |
| closure call | 1,204.22 | 1,200.95 | 1,195.85 | 8.23 | 5.73 | 3.76 | 8.24 |
| map | 1,233.41 | 1,236.31 | 1,238.13 | 17.99 | 10.98 | 17.58 | 10.88 |
| filter | 844.02 | 852.53 | 849.38 | 22.15 | 16.12 | 22.02 | 15.99 |
| reduce | 697.23 | 698.02 | 693.41 | 8.09 | 4.88 | 7.62 | 4.91 |
| push and pop | 4,330.68 | 4,351.51 | 4,329.90 | 20.30 | 11.16 | 4.66 | 20.16 |
| numeric control | 1.31 | 1.10 | 0.94 | 1.32 | 1.09 | 0.97 | 1.35 |
| Warm sum excluding control | 17,166.34 | 17,166.51 | 17,132.09 | 193.71 | 129.80 | 108.62 | 176.35 |
| First call sum excluding control | 17,746.22 | 17,832.49 | 17,832.03 | 675.63 | 621.77 | 692.35 | 639.31 |

The warm sums improved by 88.62×, 132.25× and 157.73× respectively.
These are deliberately selected coverage cases. The previous engine
interpreted the new loop patterns and ran the array callbacks through the
ordinary builtin path. These ratios include the effect of avoiding that
work. They cannot predict application speedups. The control already used
native code and remained within about 4% of its original time. Sums weight
each target case once and exclude the control. The first call row sums the
medians of the first timed calls, including any synchronous compilation.

Inferno had the lowest warm time on the seven explicit loops. Graviton had
the lowest warm time of the pinned backends on the three dense callback
kernels and the lowest first call sum. At the measured revision the callback cache tried
Graviton first. The [later code generation comparison](jit-codegen.md)
covers the specialized Inferno selector. Auto stayed in SnakeDance for the explicit
loops during this short run. Builtins have their own native kernels and
produce no VM loop iterations in the outer function. Unit tests check the
compiled callback cache, including reuse with changed captures.

## Short batches and promotion

The [cost experiment](measurements/jit-surface-cost.csv) uses the same
adaptive binary with either policy selected before the first loop entry.
It invokes the dynamic key loop 140,000 times on 128 alternating records.
Ten pairs of fresh processes alternate policy order. Each call checks its
result. The timer includes those checks and promotion.

| Policy | Median ms | SnakeDance iterations | Graviton iterations | Inferno iterations | Bailouts |
| --- | ---: | ---: | ---: | ---: | ---: |
| Adaptive | 363.11 | 524,351 | 17,255,617 | 0 | 0 |
| Fixed | 351.47 | 262,223 | 8,388,731 | 9,129,014 | 0 |

Adaptive avoided the Inferno compilation and took **3.31% longer**.
The cost estimate can miss a small benefit sustained across many calls.
The policies also differ in their first promotion threshold. This comparison
does not isolate the cost guard from those other differences. A regression
test feeds both policies enough short batches to cross the normal adaptive
threshold and checks that a subsequent long batch permits promotion.

## Method and reproduction

Measurements on 2026-12-23 used an Intel Core Ultra 9 185H, logical CPU 2,
Linux 7.3.9-1-cachyos and rustc 1.100.1. The [example](../core/engine/examples/jit_surface.rs)
uses 3,072 UTF-16 units or array elements and a 256-element numeric control.
The substring spans one code unit. The concat case consumes only the length.
The stack pair starts with an empty array. See the [raw records](measurements/jit-surface.csv)
for nanoseconds, numeric result bits and VM loop counters.

Each function first runs with a finite loop limit to disable JIT execution.
This reference still uses ordinary builtin optimizations. Each timed
invocation checks the result bits against the reference. The driver also
checks agreement across builds, native iteration counts for the current
explicit loops, and zero bailouts. Process order rotates over seven rounds.
An earlier attempt stopped when adaptive concat returned the right value
with zero native iterations. The cause is unresolved. The complete run
reported here passed every check, as did 100 additional fresh adaptive
processes checked for concat entry. The runner fails on a missed entry.

For the baseline use the engine at `5758f2a8` with the example added in
`0790ea3a`. The baseline executable was built before formatting and
output handling cleanups on that example. The JavaScript cases are identical.
Use `4e85c53b` for both current binaries. From each respective checkout
build and save the executable before changing features. Run the comparison
from the checkout containing the [driver](../benches/compare_surface.py).

```sh
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
# Baseline checkout with jit_surface
cargo build --release --locked -p boa_engine --features jit-number-bench --example jit_surface
cp target/release/examples/jit_surface /tmp/surface-before

# Updated checkout
cargo build --release --locked -p boa_engine --features jit-number-bench --example jit_surface
cp target/release/examples/jit_surface /tmp/surface-current
cargo build --release --locked -p boa_engine --features jit-inferno --example jit_surface
cp target/release/examples/jit_surface /tmp/surface-adaptive
taskset -c 2 python3 benches/compare_surface.py /tmp/surface-before \
    /tmp/surface-current /tmp/surface-adaptive /tmp/surface-results
```

The results directory must be new. To check backend selection and fallback
behavior in the engine tests, run the following commands.

```sh
for tier in snakedance graviton inferno
do
    WUSTITE_NUMBER_BACKEND=$tier cargo test --locked -p boa_engine --features jit-number-bench --lib vm::jit
done
cargo test --locked -p boa_engine --features inferno-aot --lib
```
