# Native code generation and Inferno-only AOT

The [three emitters](snakedance.md) consume the same structure map. SnakeDance
keeps a one-pass emitter and tracks changed slots while writing code.
Graviton reuses index and type proofs within the current path. Inferno
moves invariant arithmetic ahead of counted loops and specializes dense
callback kernels. Only an installed Inferno image can run natively during
[AOT execution](inferno-aot.md). Code without an image interprets.

Measurements cover the [original cycle profiles](jit-codegen-profile.md),
[shifts, array results and executable size](jit-shift-publication.md),
and [Graviton word reuse and dense callback memory](jit-register-buffer-reuse.md).

## x86-64 instruction selection

All three Number emitters select three-operand AVX scalar arithmetic,
square root and precision conversions when they save a register copy.
BMI2 variable shifts keep the batch counter in ECX. Inferno can also
combine adjacent bitwise complement and AND into BMI1 ANDN when no
control-flow edge enters the second operation. The complemented temporary
remains available for state restoration. No multiply-add contraction or
reassociation is permitted.

The process caches CPU features, including OS support for AVX. Set
`WUSTITE_X64_BASELINE=1` at startup to test the SSE2 path. For example,
run `cargo test -p boa_engine --features inferno-aot --lib` both with and
without this variable. The [AOT format](inferno-aot.md) records the required
features of each loop independently.

### BigInt multiplication

The shared Linux x86-64 runtime selects BMI2 MULX with independent ADCX
and ADOX carry chains for multiplication when each magnitude has 20 to 32
64-bit words. Four words are processed per block, with a scalar remainder.
Conversion overhead made smaller products less attractive in local testing.
Larger operands retain the existing size-dependent multiplication algorithms.
The ADX path is a runtime helper and adds no requirement to AOT images.
BigInt loops still execute in the interpreter.

### Host versus baseline

[Raw samples](measurements/jit-x64-cpu2.csv) compare the same binary with
optional instructions disabled and enabled on a Core Ultra 9 185H, Linux
x86-64, logical CPU 2. Each value is the median first-call time in ms from
11 fresh processes per configuration. Order alternated and clock frequency
was uncontrolled. The figures include compilation and runtime overhead.

| Workload | Backend | SSE2 baseline (ms) | Host (ms) |
|---|---|---:|---:|
| Variable shifts | SnakeDance | 9.725 | 7.529 |
| Variable shifts | Graviton | 9.403 | 7.352 |
| Variable shifts | Inferno | 9.387 | 7.318 |
| Complement and AND | Inferno | 4.305 | 3.380 |
| Square root | SnakeDance | 5.386 | 5.439 |
| Square root | Graviton | 4.268 | 4.402 |
| Square root | Inferno | 4.269 | 4.258 |
| Dense map | Inferno callback | 31.570 | 31.404 |
| BigInt multiplication | Interpreter | 27.818 | 21.444 |

The three loop cases use 1.5 million iterations each. The driver checks
the pinned tier and interpreter result. The map case includes allocation and
publication for 30 arrays of 65,535 elements. The BigInt case multiplies
two 32-word values 20,000 times. Neither map nor square root showed a clear
latency improvement. This comparison toggles the optional instructions
together and cannot isolate a single instruction's contribution.

```bash
CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  cargo build --release --locked -p boa_engine --example inferno_aot \
  --features inferno-aot,jit-number-bench
taskset -c 2 python3 benches/compare_x64.py target/release/examples/inferno_aot
```

## Integer specializations

The [structure map](structure_map.md) resolves bounds per definition.
A singleton can supply an immediate operand for AND, OR, XOR and shifts.
The other operand still goes through checked conversion. For an adjacent
indexed access on a straight-line path, a nonnegative AND mask leaves a
usable address index in EAX. All tiers still check the live view length.
Inferno can guard the extent once for low-bit masks on a nonnegative
counted loop and use its cyclic index reduction.

The [word loop](../core/engine/src/vm/jit/compiler/number/word.rs) is
selected once while lowering the reusable Number plan. It accepts a
straight-line recurrence with one accumulator, an increasing counter and
a stable bound. All three inputs must pass Number tag and bit-exact i32
round-trip checks at each batch entry. The index and bound must also be
nonnegative. Fractional values, negative zero and out-of-range inputs
take the ordinary checked path.

The proof follows copies and accumulator versions. Addition and subtraction
of these bounded inputs stay exact in binary64 within the short body.
Keeping just the low word is valid because a truncating operation must
close the recurrence. Examples include a signed bitwise result and guarded
Math.imul with a constant factor. An untruncated final addition, a possible
unsigned result above i32::MAX, ordinary multiplication, an unmodeled read
or an internal branch disqualifies this optimization. The emitter leaves
one full iteration for the normal tier to reconstruct scratch values and
tags before a poll or exit. The same proof applies to Inferno-only AOT.

### Variable shifts

When both operands use the same register, all three emitters share one
checked conversion. For a counted loop, Inferno can also use the exact
nonnegative i32 induction variable directly as the shift count. The left
operand must be that same counter or a constant whose low word can be
computed at compile time. BMI2 masks the count to five bits, and the
unsigned result of `>>>` is zero-extended before conversion back to Number.
The prefix leaves the final iteration to the checked loop as usual.
A wrapped address cannot serve as a linear count. Such loops and hosts
without BMI2 keep the ordinary checked path.

### Measurements

Median user cycles per additional iteration using the
[previous protocol](jit-codegen-profile.md) on the same Intel Core Ultra
9 185H, CPU 2. Each cell gives the old and new results from five pairs.
The two sets of runs were collected separately, with uncontrolled CPU
frequency. See the [baseline counters](measurements/jit-codegen-counters-cpu2.csv)
and [new counters](measurements/jit-word-counters-cpu2.csv).

| Expression | SnakeDance | Graviton | Inferno |
|---|---:|---:|---:|
| `s=(s+i)&65535` | 16.61 → 2.04 | 16.71 → 2.04 | 16.72 → 2.04 |
| `s=Math.imul(s+i,31)` | 18.52 → 4.07 | 18.25 → 4.09 | 18.20 → 4.09 |
| `s+=a[i&3]` | 7.37 → 3.85 | 7.27 → 3.72 | 7.22 → 2.12 |

A first pass using immediate masks but rechecking the index took 9.46
and 9.37 cycles on the first two tiers. Reusing the proven index and
clearing the scalar conversion destination brought both below baseline.
The variable-shift case remained near 11 cycles. These figures describe
the selected loops only. The alternate path adds code size. For example,
the masked accumulator's Inferno text grew from 173 to 369 bytes including
entry checks and the fallback. The hotter part now has five instructions.

```asm
inc eax
add esi,eax
and esi,0xffff
cmp eax,edx
jb  loop_head
```

## Scalar SSE dependencies on x86-64

Legacy SQRTSD and CVTSD2SS preserve the upper destination bits. When the
source and destination differ, a loop can depend on the previous result
even though only the low scalar is live. The SSE2 path copies the
full source with MOVAPD before computing in place. Equal register numbers
need no copy. This adds no optimization pass or CPU feature requirement.

[Measurements](measurements/jit-unary-cpu2.csv) compare the guarded-loop
build at `dcbe51e6` and the updated emitter. Each entry is the median of
11 fresh-process first calls in milliseconds, including JIT compilation.
Each function summed 1,500,000 results with a single backend selected.
The comparison runs each case against the interpreter and checks the
selected tier, native iterations and bailout counts. The last two columns
measure newly supported calls in the updated build only.

| Backend | sqrt before → after | fround before → after | sign | clz32 |
| --- | ---: | ---: | ---: | ---: |
| SnakeDance | 13.226 → 5.332 | 5.671 → 5.737 | 5.858 | 6.221 |
| Graviton | 13.126 → 4.332 | 4.451 → 3.368 | 3.479 | 3.934 |
| Inferno | 12.457 → 4.288 | 4.330 → 2.245 | 1.741 | 2.593 |

The small SnakeDance fround increase is inconclusive. These are isolated
loops on one Intel Core Ultra 9 185H with CPU 2 affinity and uncontrolled
clock frequency. Rebuild the example at each revision with Rust 1.100.1
and save the first executable separately.

```sh
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
cargo build --release --locked -p boa_engine --features inferno-aot,jit-number-bench --example inferno_aot
taskset -c 2 python3 benches/compare_unary.py "$before" target/release/examples/inferno_aot
```

## Eight explicit loops

[Raw results](measurements/jit-codegen.csv) compare `0c80bda4` with
`d42ad872`. Both include identical timing instrumentation and AOT policy.
The following sums use the eight explicit Number loops in
[jit_surface](../core/engine/examples/jit_surface.rs), including the short
numeric control. Units are microseconds except for the image size.
Each cell shows the earlier measurement followed by the new measurement.

| Backend | Image bytes | Emission µs | Compilation µs | First call µs | Warm call µs |
| --- | ---: | ---: | ---: | ---: | ---: |
| SnakeDance | 3517 → 2751 | 29.38 → 27.87 | 225.84 → 208.54 | 585.33 → 558.14 | 145.55 → 143.50 |
| Graviton | 3314 → 2653 | 39.63 → 40.00 | 234.50 → 227.00 | 550.11 → 529.08 | 98.52 → 93.92 |
| Inferno | 4962 → 4182 | 121.25 → 129.15 | 317.70 → 319.75 | 590.97 → 587.62 | 60.75 → 56.36 |

SnakeDance reduced total compilation time by 7.7% and first call time by
4.6%. Graviton improved warm execution by 4.7% with 0.9% more emission
time. Inferno improved warm execution by 7.2% with 6.5% more emission time
and 0.6% more total compilation time. The image size includes literal
pools and excludes mapping padding. Compilation includes plan lowering,
emission and executable installation. The first timed call also includes
interpreter warmup, dispatch and execution.

## Three private array kernels

These medians measure the complete warm builtin call in microseconds,
including input conversion and result publication. These kernels do not
enter through a bytecode backedge and have no outer loop timing counters.
They are excluded from the eight-loop sums.

| Operation | SnakeDance | Graviton | Inferno |
| --- | ---: | ---: | ---: |
| map | 18.08 → 17.60 | 10.82 → 11.08 | 17.61 → 8.04 |
| filter | 22.42 → 21.89 | 16.06 → 15.92 | 21.84 → 10.79 |
| reduce | 7.72 → 7.70 | 4.88 → 5.02 | 7.62 → 4.29 |

For eligible dense arrays the JIT now tries the Inferno selector first.
It processes four independent doubles with AVX2 or two with SSE2. Unaligned
loads stop at the last complete vector. VZEROUPPER precedes the scalar
tail or return on the AVX2 path. Reductions keep one ordered accumulator. Index-dependent callbacks
retain the checked selector. Tests cover both signed zeros, NaN, infinities,
odd lengths, 65,536 elements, captures and conversion side effects. The
specialized callback paths are disabled under AOT.

## Inferno-only AOT

The [cross-process driver](../benches/compare_aot.py) compiled, loaded and
ran four scalar loops seven times each. All 28 runs agreed with the
interpreter and the JIT. Each AOT run reported `[0, 0, 149997]` native
iterations, zero runtime compilation time and zero bailouts. The remaining
three iterations entered through bytecode at the function and batch
boundaries. Loading each image against a different function was rejected.

[Median times](measurements/jit-codegen-aot.csv) are in microseconds. File
bytes include identity metadata and the checksum. The AOT call excludes
offline compilation and loading. The JIT call includes warmup and compilation.
For the moving average, adding the load time can outweigh the call-time
saving on a single invocation.

| Case | File bytes | Offline compile | Load | AOT call | JIT call |
| --- | ---: | ---: | ---: | ---: | ---: |
| Counter | 166 | 25.43 | 35.98 | 12.11 | 145.97 |
| Branch | 338 | 36.37 | 41.87 | 204.12 | 287.31 |
| Moving average | 632 | 67.17 | 52.27 | 448.60 | 482.24 |
| Bitwise | 349 | 50.83 | 47.64 | 1127.40 | 1215.80 |

## Reproduction

Measurements used Linux x86-64, an Intel Core Ultra 9 185H, logical CPU 2
and rustc 1.100.1. The [driver](../benches/compare_codegen.py) rotates
the six version and backend combinations over 18 rounds in fresh processes.
It checks results against the VM reference and across builds, and verifies
the expected tier, iteration counts, emission statistics and zero bailouts
on the eight explicit loops. Each warm sample is the median of 15 calls.
The table sums per-case medians across processes. Small changes can reflect
clock noise and code layout. These microbenchmarks do not estimate overall
application throughput or automatic promotion behavior.

Run the build in each checkout, saving the example under the indicated name.
Use the checkout containing the driver for the comparison.

```sh
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
# 0c80bda4
cargo build --release --locked -p boa_engine --features jit-number-bench,jit-timing --example jit_surface
cp target/release/examples/jit_surface /tmp/tier-before
# d42ad872
cargo build --release --locked -p boa_engine --features jit-number-bench,jit-timing --example jit_surface
cp target/release/examples/jit_surface /tmp/tier-after
taskset -c 2 python3 -B benches/compare_codegen.py /tmp/tier-before /tmp/tier-after /tmp/tiers.csv

cargo build --release --locked -p boa_engine --features inferno-aot --example inferno_aot
taskset -c 2 python3 -B benches/compare_aot.py target/release/examples/inferno_aot --rounds 7
```
