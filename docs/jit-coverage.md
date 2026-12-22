# Inferno on covariance, object arrays, strings and callbacks

This run compares adaptive Wustite at `4790a811` with the same harness
before the compiler changes (`23af53ee`). It also measures each Number
backend independently and runs the same JavaScript in V8, JavaScriptCore
and SpiderMonkey. The [original numeric suite](jit-reductions.md) ran
again with the previous `9a837def` binary.

## Inputs and timing

- [sampleCovariance](jit-library.md) comes from the unmodified
  simple-statistics 7.8.8 UMD bundle. Its time includes the two means
  and all nested calls. The counters cover the selected outer function.
- [Five focused functions](../core/engine/examples/jit_coverage.js)
  measure a dot product, a product sum over rows alternating two property
  orders, two character counts and a callback computing squared differences.
  The text inputs contain 16,384 UTF-16 code units each. The wide case
  includes surrogate pairs. The array inputs have 16,384 elements each.
- The [driver](../core/engine/examples/jit_library.js) times the first
  call, discards a warmup batch of 64 calls and records eleven batches
  of 64. Each result is checked. The tables use the median time per call
  within a process, then the median across eight rounds. Each round starts
  eight fresh processes sequentially, rotating the starting engine.
- All times are **µs per call** on logical CPU 2. Startup, loading and
  input construction are excluded. Totals sum the separate medians.
  The [machine and builds](jit-engines.md#environment) use the same
  Core Ultra 9 185H, release settings, Node 26.15.0, WebKitGTK 2.54.5
  and js140 140.17.0. CPU affinity also applies to compiler threads.

## Mixed workloads after warmup on CPU 2

| Workload | Previous | Adaptive | V8 | JavaScriptCore | SpiderMonkey | Previous / adaptive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| sampleCovariance | 141.041 | 105.041 | 250.906 | 66.094 | 173.344 | 1.34× |
| Dot product | 59.972 | 16.835 | 15.461 | 14.375 | 29.470 | 3.56× |
| Mixed rows | 495.129 | 259.488 | 37.548 | 36.094 | 134.703 | 1.91× |
| Latin-1 | 71.488 | 30.576 | 57.257 | 24.688 | 46.883 | 2.34× |
| UTF-16 | 75.543 | 30.857 | 91.090 | 506.875 | 53.595 | 2.45× |
| Callback | 60.323 | 17.359 | 111.039 | 22.812 | 44.447 | 3.48× |
| Sum of medians | 903.496 | 460.156 | 563.301 | 670.938 | 482.441 | 1.96× |

Adaptive Wustite took 49.1% less time than the previous build. The mixed
rows alone account for 56.4% of its warm total. This case took 6.91×
as long as V8 and 7.19× as long as JavaScriptCore. The other cases have
different leaders. In particular the wide-string input accounts for
most of JavaScriptCore's total here.

## Mixed workloads after warmup with default CPU affinity

| Workload | Previous | Adaptive | V8 | JavaScriptCore | SpiderMonkey | Previous / adaptive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| sampleCovariance | 141.085 | 104.304 | 248.116 | 69.844 | 173.397 | 1.35× |
| Dot product | 60.032 | 16.881 | 16.826 | 14.375 | 29.572 | 3.56× |
| Mixed rows | 429.468 | 221.791 | 33.124 | 36.719 | 135.712 | 1.94× |
| Latin-1 | 72.490 | 30.657 | 52.942 | 24.688 | 46.696 | 2.36× |
| UTF-16 | 75.868 | 30.804 | 166.095 | 465.469 | 53.663 | 2.46× |
| Callback | 60.467 | 17.353 | 115.089 | 22.812 | 44.359 | 3.48× |
| Sum of medians | 839.410 | 421.791 | 632.191 | 633.906 | 483.398 | 1.99× |

## Mixed workload totals including pinned tiers

| Configuration | First, CPU 2 | First, default | Warm, CPU 2 | Warm, default |
| --- | ---: | ---: | ---: | ---: |
| Previous adaptive | 2209.377 | 2224.523 | 903.496 | 839.410 |
| Adaptive | 1959.656 | 1960.316 | 460.156 | 421.791 |
| SnakeDance | 2136.582 | 2074.941 | 1452.523 | 1426.980 |
| Graviton | 1740.422 | 1702.809 | 1075.306 | 1063.571 |
| Inferno | 1099.619 | 1133.003 | 472.340 | 433.953 |
| V8 | 13241.253 | 6319.872 | 563.301 | 632.191 |
| JavaScriptCore | 8320.000 | 5190.000 | 670.938 | 633.906 |
| SpiderMonkey | 7033.936 | 3247.436 | 482.441 | 483.398 |

## Original library functions after warmup on CPU 2

| Workload | Previous | Adaptive | V8 | JavaScriptCore | SpiderMonkey | Previous / adaptive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| sumSimple | 16.253 | 16.320 | 14.355 | 14.375 | 18.383 | 1.00× |
| sum | 39.857 | 36.252 | 23.764 | 24.062 | 73.641 | 1.10× |
| rootMeanSquare | 17.347 | 17.350 | 14.364 | 14.375 | 18.705 | 1.00× |
| max | 13.019 | 13.106 | 11.928 | 19.375 | 41.912 | 0.99× |
| min | 12.957 | 13.046 | 11.859 | 18.438 | 26.955 | 0.99× |
| product | 23.289 | 23.330 | 21.503 | 21.562 | 21.540 | 1.00× |
| Sum of medians | 122.722 | 119.404 | 97.774 | 112.188 | 201.136 | 1.03× |

The warm total fell by 2.7%. Almost all of that difference comes from
the compensated sum. On this suite adaptive Wustite took 1.22× as long
as V8 and 1.06× as long as JavaScriptCore. Small differences on individual
functions may be ordinary run-to-run variation.

## Checks and tiering

All 1,152 result records matched the interpreter's IEEE-754 bits. Every
Wustite record passed the 99% native iteration check and reported zero
bailouts. Each of the new adaptive build's 144 records used all three
tiers, with one promotion trial and no rollback. The previous adaptive
build rolled back once in the CPU 2 mixed suite and twice with default
affinity. Rollbacks retain an earlier compiled tier.

## Generated code and limits

All three Number tiers consume the [shared structure map](snakedance.md).
Two adjacent numeric property projections from a common array now share
one borrow and shape lookup per row. They still allocate and fill separate
columns for each batch. Numeric leaf functions can have up to three
arguments. The timed callback uses two. Tests cover three arguments,
push order, changed targets, inherited fields, accessors, unequal array
lengths and string comparisons involving surrogate halves.

A separate disassembly run on the release build found a specialized
Inferno loop for each of the six workloads. The compact in-place increment
form occurs in all five focused functions. The library uses two temporary
registers for its increment. The following is the inner callback loop
after guards, with the difference computed once.

```asm
loop:
    movsd  xmm0, QWORD PTR [r9+rax*8]
    movsd  xmm1, QWORD PTR [r10+rax*8]
    subsd  xmm0, xmm1
    mulsd  xmm0, xmm0
    addsd  xmm4, xmm0
    inc    eax
    cmp    eax, edx
    jb     loop
```

Code inspection shows what was emitted. The measured speedups include
all compiler and runtime changes together. The checked kernel still runs
the last iteration of each batch to restore observable state. An unsupported
loop, a mismatched argument or an out-of-bounds view retains the checked
path or returns to the VM. These workloads cover selected operations on
one machine and do not establish a general JavaScript engine ranking.

## Reproduction

Use the [release commands](jit-engines.md#reproduction) at `4790a811`
for `adaptive` and `pinned`. Build `jit_library` with `jit-inferno` and
the same release settings at `23af53ee` for `previous`, and at `9a837def`
for `previous-numeric`. Save all four executables under `$work`.
The first command below runs with a finite interpreter budget and reports
reference checksums. The output CSV paths must be new.

```sh
"$work/adaptive" --peers --coverage --reference
taskset -c 2 python3 benches/compare_engines.py "$work/adaptive" --coverage \
  --previous "$work/previous" --pinned "$work/pinned" \
  --jsc /usr/lib/webkitgtk-6.0/jsc --js js140 --raw "$work/coverage.csv"
python3 benches/compare_engines.py "$work/adaptive" --coverage \
  --previous "$work/previous" --pinned "$work/pinned" \
  --jsc /usr/lib/webkitgtk-6.0/jsc --js js140 --raw "$work/default.csv"
taskset -c 2 python3 benches/compare_engines.py "$work/adaptive" \
  --previous "$work/previous-numeric" --pinned "$work/pinned" \
  --jsc /usr/lib/webkitgtk-6.0/jsc --js js140 --raw "$work/numeric.csv"
```

Raw batch times in ns and tier counters are available for the mixed
suite on [CPU 2](measurements/jit-coverage-cpu2.csv) and with
[default affinity](measurements/jit-coverage-default.csv), plus the
[numeric rerun](measurements/jit-coverage-numeric-cpu2.csv).
