# Inferno numeric reductions compared with three JavaScript engines

See the [mixed workload comparison](jit-coverage.md) for the follow-up
with covariance, object arrays, strings, callbacks and a rerun of this suite.

The shared [simple-statistics driver](../core/engine/examples/jit_library.js)
ran unchanged on the previous adaptive Wustite build (`6858c2c2`), the new
build (`9a837def`), its three pinned Number tiers and three external
engines. Each round rotated eight fresh processes. Both Wustite versions
were timed again in the same run. The CPU, engine versions, release settings
and input sizes match the [original cross-engine comparison](jit-engines.md).

## Warm time on logical CPU 2

Microseconds per JavaScript call on 16,384 elements. Each process ran one
first call, 64 warmup calls and eleven timed batches of 64. The table uses
the median batch time divided by 64, then the median across eight rounds.

| Export         | Previous | Adaptive |     V8 | JavaScriptCore | SpiderMonkey | Previous / adaptive |
| -------------- | -------: | -------: | -----: | -------------: | -----------: | ------------------: |
| sumSimple      |  163.552 |   16.297 | 14.356 |         14.375 |       18.393 |              10.04× |
| sum            |  284.197 |   39.935 | 23.048 |         24.375 |       72.336 |               7.12× |
| rootMeanSquare |  120.462 |   17.356 | 14.345 |         14.375 |       18.471 |               6.94× |
| max            |   97.541 |   13.065 | 11.852 |         19.375 |       41.775 |               7.47× |
| min            |   97.892 |   12.960 | 11.877 |         18.438 |       26.928 |               7.55× |
| product        |   35.719 |   23.298 | 21.548 |         21.562 |       21.578 |               1.53× |
| Sum of medians |  799.364 |  122.911 | 97.027 |        112.500 |      199.480 |               6.50× |

The gap to V8 fell from 8.24× to 1.27×. The compensated sum accounts
for about 65% of the remaining time difference. The new adaptive result
took 9.3% longer than JavaScriptCore and 38.4% less time than SpiderMonkey.
These ratios cover only these six numeric loops on this machine.

## First calls, tier choices and scheduling

All times are sums of six medians in microseconds. First calls exclude
process startup, UMD loading and input preparation. The default affinity
run allowed threads on CPUs 0–21. First-call timings may include lazy
compilation, scheduling noise and the host timer's measurement error.

| Configuration     | First, CPU 2 | First, default | Warm, CPU 2 | Warm, default |
| ----------------- | -----------: | -------------: | ----------: | ------------: |
| Previous adaptive |     1423.935 |       1428.412 |     799.364 |       802.113 |
| Current adaptive  |     1287.584 |       1249.029 |     122.911 |       122.847 |
| SnakeDance        |     1415.568 |       1443.510 |     875.405 |       879.352 |
| Graviton          |     1128.858 |       1169.033 |     608.019 |       611.413 |
| Inferno           |      581.024 |        628.116 |     122.845 |       123.303 |
| V8                |     7748.328 |       3555.805 |      97.027 |        97.108 |
| JavaScriptCore    |     5530.000 |       2800.000 |     112.500 |       112.188 |
| SpiderMonkey      |     3936.036 |       2219.483 |     199.480 |       201.048 |

All 768 records matched the interpreter's result bits, and all Wustite
runs reported zero bailouts. The new adaptive build used all three tiers
on every export. Each of its 96 records showed one Graviton-to-Inferno
trial and no rollback. A separate deterministic test supplies slower
candidate timings and verifies that the original executable is restored.
Actual rollbacks depend on the input and machine.

## Generated code

The [new emitter](../core/engine/src/vm/jit/compiler/inferno/number/reduction.rs)
uses the shared Number plan. It checks the induction variable, input tags
and physical view extent before a pure SSA loop. The checked kernel still
executes the last iteration to restore exact VM state. The original
`sum` code had five static element-load sites, with two on opposite
branches. The new prefix has one element load per iteration.

For example, disassembly of the generated Inferno fast loop for
`sumSimple` on a dense f64 array showed these five instructions.

```asm
loop:
    movsd  xmm0, QWORD PTR [r9+rax*8]
    addsd  xmm7, xmm0
    inc    eax
    cmp    eax, edx
    jb     loop
```

Keeping the general kernel increases code size. During inspection
the `sumSimple` image grew from 750 to 847 bytes and the `sum` image from
1,547 to 1,730 bytes. The benchmark used ordinary release binaries without
the temporary disassembly instrumentation. No tier-specific speedup can
be attributed to a single optimization from this comparison alone.

## Reproduction

Build the [two current binaries](jit-engines.md#reproduction) and save
the adaptive example from a separate checkout of `6858c2c2` as
`$work/previous`. Run from the current checkout with a fresh output path.

```sh
taskset -c 2 python3 benches/compare_engines.py "$work/adaptive" \
  --previous "$work/previous" --pinned "$work/pinned" \
  --node node --jsc /usr/lib/webkitgtk-6.0/jsc --js js140 --raw "$work/new-cpu2.csv"
python3 benches/compare_engines.py "$work/adaptive" \
  --previous "$work/previous" --pinned "$work/pinned" \
  --node node --jsc /usr/lib/webkitgtk-6.0/jsc --js js140 --raw "$work/new-default.csv"
```

The [CPU 2 CSV](measurements/jit-reductions-cpu2.csv) and
[default affinity CSV](measurements/jit-reductions-default.csv) include
per-batch times in ns. Blank counters are unavailable for that build.
