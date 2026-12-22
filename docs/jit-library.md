# Running simple-statistics through the three JIT tiers

The [example](../core/engine/examples/jit_library.rs) loads the full
[unmodified simple-statistics 7.8.8 UMD bundle](../core/engine/tests/assets/simple-statistics/README.md)
in a fresh realm. It invokes six public functions with ordinary JavaScript
arrays and reads the first loop's counters from each exported function's
own code block. Input creation and library loading are outside the timer.

The [cross-engine benchmark](jit-engines.md) uses the same exports and inputs
with a shared JavaScript driver for Wustite, V8, JavaScriptCore and SpiderMonkey.

## Coverage

| Export | Compiled work |
| --- | --- |
| `max`, `min` | Comparisons and short-circuit assignments |
| `sumSimple` | Numeric `typeof` check, cold return, addition |
| `sum` | Compensated addition with two guarded `Math.abs` calls per iteration and repeated element reads |
| `rootMeanSquare` | Guarded `Math.pow(x, 2)` in the loop. The final square root runs on the VM |
| `product` | Multiplication, already supported in the baseline |

These are loop specializations. The compiler has no library-specific dispatch.
The [tests](../core/engine/src/vm/jit/tests/library.rs) exercise mixed values,
holes, getters, modified Math methods, signed zeros, infinities, NaN,
cancellation and cold returns. They check native iteration counts in addition
to JavaScript results. Other exports and distributions were not evaluated.

## Measurements

Warm median time in microseconds per call on 16,384 elements. The last
row sums the six medians with one call per function. [Raw times in ns,
native iterations, bailouts and result bits](measurements/jit-library.csv)
cover 150 cases.

| Function | Before | SnakeDance | Graviton | Inferno | Adaptive | Before / adaptive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| sumSimple | 4754.265 | 162.244 | 141.669 | 162.041 | 163.228 | 29.13× |
| sum | 22732.100 | 345.591 | 291.033 | 288.693 | 344.887 | 65.91× |
| rootMeanSquare | 10536.379 | 118.495 | 100.005 | 118.703 | 118.410 | 88.98× |
| max | 2840.296 | 97.189 | 82.699 | 94.262 | 97.069 | 29.26× |
| min | 2831.400 | 94.080 | 82.938 | 94.307 | 94.599 | 29.93× |
| product | 40.873 | 40.882 | 36.708 | 34.222 | 40.952 | 1.00× |
| Sum of medians | 43735.313 | 858.481 | 735.052 | 792.228 | 859.145 | 50.91× |

The baseline at `727bd6ca` ran only the product loop natively.
At `dcfc552f`, every function ran over 190,000 native iterations across
12 calls in each configuration, with zero bailouts on this dense input.
All modes returned identical result bits for each function. Adaptive runs
used SnakeDance and Graviton. The workload ended before Inferno promotion.
The pinned Graviton build had the smallest sum of medians here. The three
pinned builds use the same binary with different environment settings.

The first JIT-enabled calls summed to 44.129 ms before and 1.364 ms after.
The interpreter references summed to 45.725 ms and 46.551 ms respectively.
This is a local comparison of selected numeric loops. The change includes
the interpreter's square fast path. The ratio does not isolate individual
optimizations or estimate a whole application speedup.

## Reproduction

Tested on Linux x86-64, Intel Core Ultra 9 185H, logical CPU 2, Rust 1.100.1.
Use a separate checkout of `727bd6ca` for the baseline. Run the first
build there and save its binary as `before`. In the updated checkout run
both builds, saving the binaries separately before switching features.

```sh
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
cargo build --locked --release -p boa_engine --features jit-inferno --example jit_library
cp target/release/examples/jit_library /tmp/jit-library-adaptive
cargo build --locked --release -p boa_engine --features jit-number-bench --example jit_library
cp target/release/examples/jit_library /tmp/jit-library-pinned
taskset -c 2 /tmp/jit-library-adaptive
for tier in snakedance graviton inferno; do
  WUSTITE_NUMBER_BACKEND="$tier" taskset -c 2 /tmp/jit-library-pinned
done
cargo test --locked -p boa_engine --features inferno-aot --lib vm::jit::tests::library
```

Each process runs one reference call and eleven timed interpreter calls
with a finite loop limit. It then restores the unlimited budget, times
one JIT-enabled call and takes the median of eleven subsequent calls.
The first JIT-enabled call includes compilation and benefits from warmed
interpreter caches. Warm calls may include tier changes. Every call must
match the initial result bits. Use `--dump` to inspect bytecode.

For the recorded data the first round ran before, SnakeDance, adaptive
(`after`), Graviton and Inferno in that order. Rotate the order left by
one place for each of the next four rounds. Take each function's median
across the five processes before summing.
