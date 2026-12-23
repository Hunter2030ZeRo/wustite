# Graviton word reuse and dense callback memory

Linux x86-64, Intel Core Ultra 9 185H, CPU 2, comparing `0058b38b` with
`5b319592`. Both examples used the [profiling build](jit-codegen-profile.md#reproduction).
Builds finished before timing. CPU frequency was uncontrolled. These are
microbenchmarks of pinned tiers.

## Graviton before forward joins

The [word tracker](../core/engine/src/vm/jit/compiler/graviton/number/words.rs)
records which XMM slots have already been converted to the low word in
EAX or R8D. Graviton can consume those words again until an overwrite,
clobber or join. Only an operation that already needs a word can reuse it.
The original double and tag remain available for the VM. The checked
conversion still handles nonfinite values and the signed i64 sentinel.
The non-BMI2 shift path consumes R8D while preserving ECX, so the
tracker discards that register's aliases.

Each cell gives the median change from five pairs of runs. The metric is
the difference in user counters at 12,500,000 and 500,000 iterations,
divided by 12 million. The builds and lengths alternate order.
[All 180 results](measurements/jit-graviton-words-cpu2.csv) matched
Node.js 26.15.1 at both lengths and reported zero bailouts.

| Loop body | Cycles per iteration | Instructions per iteration |
|---|---:|---:|
| Variable shifts | 9.39 → 8.28 | 34 → 25 |
| `((i^13)<<3)&255` | 8.00 → 4.77 | 29 → 23 |
| Repeated right operand | 9.40 → 8.48 | 34 → 28 |
| Shift, XOR and mask | 11.62 → 7.88 | 38 → 30 |
| Commuted AND after shift | 9.10 → 5.73 | 30 → 24 |
| Branch join | 9.21 → 9.63 | 42 → 42 |
| Two shifts followed by OR and mask | 11.10 → 7.85 | 37 → 31 |
| Existing integer recurrence | 2.02 → 2.04 | 5 → 5 |
| Existing masked index | 3.57 → 3.48 | 19 → 19 |

Crossing the branch join did not remove any instructions. Its cycle
median rose by 4.6%. Median reported JIT time across 90 fresh processes
per build rose from 55.37 to 58.27 µs. These timings include more than
instruction selection and do not isolate the cause of either increase.

## Forward joins and temporary words

The same profiling build and counter method were used for three comparisons.
All 600 runs matched Node.js 26.15.1 for the ten expressions at both lengths.
Every run spent at least 99% of its iterations in Graviton with zero bailouts.

1. [Forward joins](measurements/jit-graviton-joins-cpu2.csv), `79514cd0` to
   `0efd3963`. Each arm of the conditional writes a word into the same slot
   and EAX. The join can omit a checked conversion even when the arms
   produce different values. Both branch tests retired three fewer
   instructions and one fewer branch per iteration. The cycle medians
   fell from 8.96 to 7.73 for `join` and from 10.46 to 9.62 for `diamond`.
2. [Temporary words](measurements/jit-graviton-xmm-cpu2.csv), `0efd3963` to
   `0beedafd`. In `((i^13)<<3)&255`, the XOR feeds the shift in EAX.
   Its slot is then reused for 255. Disassembly confirmed removal of
   `xorpd`, `cvtsi2sd` and a separate overwritten `movapd`. Cycles fell
   from 4.79 to 4.29. The shift in `(n & (i << 3)) | 1` also lost its
   conversion pair, taking the loop from 5.53 to 4.97 cycles.
3. [Both changes](measurements/jit-graviton-combined-cpu2.csv), `79514cd0`
   to `0beedafd`. The table reports a separate run of the two endpoints.

| Case in `profile_codegen.py` | Cycles per iteration | Instructions per iteration |
|---|---:|---:|
| shifts | 8.29 → 8.30 | 25 → 25 |
| chain | 4.79 → 4.27 | 23 → 20 |
| rhs | 8.45 → 8.48 | 28 → 28 |
| shift_xor | 7.86 → 7.92 | 30 → 30 |
| reverse | 5.52 → 4.98 | 24 → 22 |
| join | 9.01 → 7.76 | 42 → 39 |
| diamond | 10.50 → 9.63 | 56 → 53 |
| shift_mask | 7.81 → 7.74 | 31 → 30 |
| bits | 2.02 → 2.02 | 5 → 5 |
| mask | 3.48 → 3.51 | 19 → 19 |

Median reported JIT time across 100 processes per endpoint was 58.21 µs
before and 59.35 µs after. This includes setup. CPU frequency was
uncontrolled. Small changes in either direction should be treated with
caution. These loop measurements do not predict application throughput.

The reverse scan assumes all slots are live at control transfers and
block boundaries. It can forward the left operand of a shift through EAX.
A different shift count still needs its own value. Guards still run even
when the output copy is omitted. On failure the VM replays from the
original frame. On a successful poll every visible slot is materialized.
SnakeDance and Inferno continue to request a Number destination from
the shared instruction writer.

### WusRT release size

With the default release profile (`cargo build --release --offline --locked
-p wusrt`), the stripped x86-64 `wrt` grew from 33,877,096 bytes at
`79514cd0` to 33,881,320 at `0beedafd` (+4,224 bytes, 0.0125%).
The ELF `.text` section grew from 14,234,481 to 14,238,577 bytes.
Both builds used the same source directory. When switching between
archives with preserved timestamps, verify that Cargo actually recompiles
the engine before measuring the second executable.

### Replay check

For both `chain` and `diamond`, XOR the expression being added to `s`
with `(1 / (i - 70000))` before accumulating it. With `n = 170003`, the
division produces infinity once. Both the host and forced baseline
(`WUSTITE_X64_BASELINE=1`) Graviton runs reported one bailout and 169,963
native iterations each. The sums matched the interpreter at 21,079,648
for `chain` and 21,630,360 for `diamond`.

## Dense callback memory

The [array kernels](../core/engine/src/vm/jit/compiler/number/array.rs)
share a private numeric conversion buffer and a separate filter mask
per thread. Maximum retained payload is 1 MiB per thread if both reach
65,536 doubles. Published JS arrays own their storage. Reductions return
a scalar without an intermediate result vector.

The following allocation check counted glibc malloc, calloc and realloc
requests in separate instrumented runs of the pinned Inferno example.
Subtracting one call from 101 calls on 65,535 elements discounts initial
setup and the first buffer allocation. A large request means at least
524,280 bytes. These are requested bytes across a process, including
unrelated work. They cannot be used to infer peak resident memory.

| Input and operation | Large requests per 100 extra calls | Total bytes requested |
|---|---:|---:|
| Double filter, half retained | 100 → 0 | 78,782,230 → 26,352,630 |
| Double filter, none retained | 100 → 0 | 52,566,230 → 136,630 |
| Double filter, all retained | 100 → 100 | 52,566,230 → 52,566,230 |
| Integer map | 200 → 100 | 104,994,347 → 52,566,347 |
| Integer reduce | 100 → 0 | 52,491,387 → 58,587 |

With no allocation instrumentation, the following [timings](measurements/jit-batch-reuse-cpu2.csv)
are JS call medians in milliseconds over seven alternating pairs of
processes per case. The results include setup, compilation and GC.
The two columns use different workloads. Each cell compares the same
input before and after. Small differences may reflect run-to-run variation.

| Operation | 4,096 elements × 6,000 calls | 65,535 elements × 700 calls |
|---|---:|---:|
| Map | 61.74 → 59.56 | 208.73 → 208.33 |
| Filter, all retained | 92.42 → 86.13 | 258.32 → 257.34 |
| Filter, half retained | 80.77 → 78.16 | 208.62 → 201.83 |
| Filter, none retained | 49.54 → 45.61 | 93.47 → 78.04 |
| Reduce | 28.99 → 28.56 | 63.48 → 63.13 |

A trial that grew the mask by extending the shared vector on a miss
regressed the full filter. Perf annotation showed repeated zero stores
and vector length updates. Constructing a fresh initialized vector on
a miss eliminated that loop in the measured build. On a hit all active
lanes are overwritten by the callback before compaction.

## Reproducing the timing runs

Save the two example binaries as absolute paths in `before` and `after`.
Run the following commands from the later checkout.

```bash
python3 -B benches/profile_codegen.py "$before" --compare-words "$after" > words.csv
python3 -B benches/profile_codegen.py --summarize words.csv
python3 -B benches/compare_batches.py "$before" "$after" --size 4096 --steps 6000
python3 -B benches/compare_batches.py "$before" "$after"
```
