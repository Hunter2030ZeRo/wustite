# Guarded inlining and Math on Linux x86-64

The [benchmark](../core/engine/examples/jit_inline.rs) exercises eight
previously interpreted loops. Each reads 4,096 Numbers in a dense array.
The input cycles through integers from −128 to 128. A ninth loop calling
`Math.abs` directly was already native and serves as a control.

## Results

[Raw measurements](measurements/jit-inline.csv) compare `41f5c1f1` with
`202c9312`. Times are in microseconds. Compilation is included in the
first call. The ratio compares warm totals.

| Tier | Earlier warm | New warm | Ratio | New first call | New compilation | Control warm, earlier → new |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| SnakeDance | 23,337.08 | 212.48 | 109.8× | 804.49 | 306.47 | 25.56 → 25.84 |
| Graviton | 23,366.35 | 125.24 | 186.6× | 746.78 | 328.51 | 13.38 → 13.62 |
| Inferno | 23,355.81 | 77.13 | 302.8× | 815.09 | 450.64 | 5.07 → 5.05 |

Warm call by case in microseconds, new build only.

| Case | Operation | SnakeDance | Graviton | Inferno |
| --- | --- | ---: | ---: | ---: |
| lower | min with a literal | 30.12 | 15.48 | 5.10 |
| upper | max with an index expression | 32.75 | 16.25 | 5.66 |
| clamp | nested max and min | 37.43 | 18.67 | 7.56 |
| product | imul with 2654435761 | 32.18 | 16.03 | 6.52 |
| poly | long polynomial callback | 20.91 | 13.94 | 8.01 |
| bucket | two-argument remainder callback | 31.49 | 23.89 | 31.09 |
| magnitude | abs with a captured offset | 11.63 | 9.03 | 5.36 |
| clip | nested clamp callback | 15.96 | 11.96 | 7.82 |
| control | direct abs | 25.84 | 13.62 | 5.05 |

A [separate native comparison](measurements/jit-imul.csv) isolates the
constant multiplier change between `48a19348` and `202c9312`. Inferno
took 18.17 µs before and 6.58 µs after on product (2.76×).
Both builds executed the loop in machine code. The checked path still
handles variable multipliers. Graviton remained fastest on bucket in the
main comparison.

## Verification and scope

The [driver](../benches/compare_inline.py) rotates six binary and backend
combinations through six rounds on logical CPU 2 of an Intel Core Ultra 9
185H. Each combination runs in a fresh process. Each case gets a separate
context. A run under a finite loop budget provides the VM reference before
timing. The first unlimited call includes warmup, compilation and execution.
The warm sample is the median of the next 11 calls. The tables use medians
over six processes per case. Totals sum case medians excluding the control.

Each timed call matched the reference result bits. The driver also compares
bits across builds and tiers, and checks inlined site counts and bailouts.
Each new case executed 49,108 of 49,152 timed iterations in the selected
backend with zero bailouts. The baseline `41f5c1f1` recorded zero native
iterations in the eight cases. These ratios describe coverage gains on the
selected inputs. They cannot predict a general application speedup.
The benchmark pins Number tiers and does not measure adaptive promotion.
The new guards require a live context. [AOT](inferno-aot.md) stays
Inferno-only with runtime tiering disabled.

## Reproduction

Build in separate checkouts of each listed revision using the same toolchain
(measured with rustc 1.100.1). Save the three executables under distinct
names. Run the Python commands in the checkout containing the driver, with
unused CSV output paths.

```sh
CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  cargo build --release --locked -p boa_engine --features jit-number-bench,jit-timing --example jit_inline
cp target/release/examples/jit_inline "/tmp/inline-$(git rev-parse --short=8 HEAD)"
```

```sh
taskset -c 2 python3 benches/compare_inline.py /tmp/inline-41f5c1f1 /tmp/inline-202c9312 /tmp/inline.csv
taskset -c 2 python3 benches/compare_inline.py --native-baseline /tmp/inline-48a19348 /tmp/inline-202c9312 /tmp/imul.csv
```
