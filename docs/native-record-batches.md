# Native record and TypedArray loops

Building and reading 100,000 three-field objects took **161 ms before,
98 ms with native code block reuse and 27 ms with both changes** in
the standalone shell. Most of the reduction in process PSS came from
code block reuse. Object construction still dominates this workload.
The isolated read phase took 3 ms, while building the array took 23.5 ms.
These are independent runs, so medians need not add up.

WusRT took 168.5 ms before and 27 ms after. Its isolated read time
fell from 42 to 3 ms once function-local reductions could use the same
bounded path. A separate function wrapper already used a Number kernel for the page walk.

The churn case creates ten short-lived arrays with a function argument
in a field expression. This expression falls outside the new literal
kernel. The cache-only and final medians were 47 and 48 ms. These
samples show no further gain from native batches on that case.

The 16 MiB page walk performs only 4,096 reads. Its isolated median fell
below the 1 ms timer resolution. The additional scan reads the same
buffer every 64 bytes and fell from 206.5 to 1 ms in the shell. Both use prefilled buffers. The combined typed
case includes allocation and fill. All tests are cold script launches,
so these times include any warm-up and compilation during the JS loop.
They cannot establish a steady-state engine ranking.


## Standalone engines

Medians from [396 samples](measurements/native-batch-engines.csv) with
six fresh processes per case and host. The Cache column isolates the
shared native call frame bytecode. The Wustite column includes
the record and typed array kernels.

### Work time in milliseconds

| Case | Before | Cache | Wustite | V8 | JSC | SpiderMonkey |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| typed | 8.5 | 7 | 4 | 5 | 5 | 4 |
| typed-alloc | 3 | 3 | 3 | 0 | 0 | 0 |
| typed-fill | 1 | 1 | 1 | 4 | 4 | 4 |
| typed-read | 5 | 3 | 0 | 1 | 1 | 0 |
| objects | 161 | 98 | 27 | 14 | 15 | 10 |
| objects-build | 124 | 56.5 | 23.5 | 8 | 10 | 6 |
| objects-read | 48 | 43 | 3 | 8 | 4 | 5 |
| objects-wide | 196 | 108 | 32.5 | 16 | 15.5 | 12.5 |
| churn | 75.5 | 47 | 48 | 8 | 13 | 10 |
| json-parse | 13 | 13.5 | 13 | 3 | 2.5 | 5 |
| typed-scan | 206.5 | 160 | 1 | 2 | 11 | 3.5 |

### PSS and peak RSS in MiB

| Case | Before | Cache | Wustite | V8 | JSC | SpiderMonkey |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| typed | 24.9 / 27.2 | 23.4 / 25.7 | 23.5 / 25.8 | 34.9 / 37.5 | 54.7 / 67.5 | 29.1 / 33.7 |
| typed-alloc | 23.1 / 25.4 | 23.0 / 25.3 | 22.9 / 25.2 | 15.0 / 17.6 | 37.1 / 50.0 | 11.5 / 16.2 |
| typed-fill | 23.2 / 25.5 | 23.2 / 25.5 | 23.1 / 25.4 | 31.1 / 33.7 | 53.2 / 66.1 | 27.7 / 32.3 |
| typed-read | 24.9 / 27.2 | 23.5 / 25.8 | 23.4 / 25.7 | 34.6 / 37.2 | 54.7 / 67.5 | 29.1 / 33.8 |
| objects | 24.8 / 27.4 | 19.6 / 22.1 | 19.8 / 22.3 | 30.8 / 33.9 | 52.4 / 65.3 | 20.3 / 24.9 |
| objects-build | 24.7 / 27.0 | 19.6 / 21.9 | 19.5 / 22.0 | 30.7 / 33.4 | 51.4 / 64.3 | 20.2 / 24.9 |
| objects-read | 24.9 / 27.3 | 19.5 / 22.0 | 19.6 / 22.2 | 31.1 / 34.1 | 52.4 / 65.3 | 20.2 / 24.9 |
| objects-wide | 29.4 / 31.9 | 24.1 / 26.6 | 24.2 / 26.7 | 31.8 / 34.6 | 52.4 / 65.4 | 23.3 / 28.0 |
| churn | 9.8 / 12.1 | 9.3 / 11.6 | 9.3 / 11.7 | 26.1 / 28.8 | 47.2 / 61.4 | 20.8 / 25.4 |
| json-parse | 11.8 / 14.1 | 11.8 / 14.1 | 11.8 / 14.1 | 17.0 / 19.6 | 37.6 / 52.3 | 14.8 / 19.5 |
| typed-scan | 25.0 / 27.3 | 23.4 / 25.7 | 23.4 / 25.7 | 39.4 / 42.0 | 58.8 / 71.8 | 29.4 / 34.0 |

### Launch through verified result in milliseconds

| Case | Before | Cache | Wustite | V8 | JSC | SpiderMonkey |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| typed | 11.2 | 9.2 | 6.3 | 14.2 | 23.7 | 18.5 |
| typed-alloc | 5.2 | 5.3 | 5.2 | 9.3 | 18.2 | 14.5 |
| typed-fill | 6.0 | 6.0 | 6.3 | 13.1 | 21.8 | 18.2 |
| typed-read | 11.1 | 9.4 | 6.2 | 14.1 | 23.3 | 18.7 |
| objects | 164.0 | 100.3 | 29.3 | 24.0 | 34.0 | 24.3 |
| objects-build | 126.4 | 59.0 | 26.4 | 17.7 | 28.7 | 21.7 |
| objects-read | 168.3 | 102.2 | 29.3 | 25.4 | 36.3 | 26.2 |
| objects-wide | 198.6 | 110.6 | 35.3 | 24.9 | 34.4 | 29.4 |
| churn | 78.1 | 50.0 | 50.6 | 17.9 | 32.2 | 25.1 |
| json-parse | 15.6 | 15.7 | 16.0 | 12.7 | 20.9 | 19.4 |
| typed-scan | 212.8 | 166.0 | 7.2 | 17.3 | 32.5 | 21.8 |

## Runtimes

Medians from [128 samples](measurements/native-batch-runtimes.csv) with
four fresh processes per case and host. These execute CommonJS scripts.
Node.js and Bun use their own bundled engines.

### Work time in milliseconds

| Case | WusRT before | WusRT | Node.js | Bun |
| --- | ---: | ---: | ---: | ---: |
| typed | 5 | 4.5 | 4.5 | 10.5 |
| objects | 168.5 | 27 | 21 | 8 |
| objects-build | 128.5 | 24 | 15 | 5.5 |
| objects-read | 42 | 3 | 8.5 | 2 |
| objects-wide | 183 | 32.5 | 29.5 | 9 |
| churn | 97 | 53.5 | 10.5 | 9 |
| json-parse | 15.5 | 15 | 7 | 2 |
| typed-scan | 1 | 1 | 3 | 5 |

### PSS and peak RSS in MiB

| Case | WusRT before | WusRT | Node.js | Bun |
| --- | ---: | ---: | ---: | ---: |
| typed | 32.9 / 35.4 | 32.3 / 34.8 | 35.3 / 70.6 | 30.2 / 32.8 |
| objects | 33.8 / 36.3 | 28.2 / 30.8 | 31.3 / 70.9 | 25.0 / 28.3 |
| objects-build | 33.8 / 36.3 | 27.8 / 30.4 | 32.9 / 72.1 | 24.0 / 27.2 |
| objects-read | 33.8 / 36.4 | 28.6 / 31.1 | 32.3 / 71.6 | 24.9 / 28.3 |
| objects-wide | 38.2 / 40.8 | 33.1 / 35.6 | 35.7 / 75.3 | 26.6 / 30.0 |
| churn | 18.8 / 21.3 | 18.1 / 20.6 | 24.3 / 61.8 | 25.8 / 29.3 |
| json-parse | 20.6 / 23.6 | 20.6 / 23.6 | 22.0 / 54.8 | 16.3 / 18.9 |
| typed-scan | 32.8 / 35.4 | 32.5 / 35.1 | 36.8 / 76.1 | 34.0 / 36.6 |

### Launch through verified result in milliseconds

| Case | WusRT before | WusRT | Node.js | Bun |
| --- | ---: | ---: | ---: | ---: |
| typed | 42.0 | 41.8 | 35.9 | 15.8 |
| objects | 206.4 | 64.4 | 57.2 | 13.5 |
| objects-build | 166.6 | 61.6 | 50.8 | 11.0 |
| objects-read | 210.8 | 64.4 | 54.8 | 13.8 |
| objects-wide | 220.5 | 69.5 | 62.3 | 14.0 |
| churn | 134.4 | 91.3 | 42.4 | 13.7 |
| json-parse | 52.6 | 52.8 | 37.3 | 6.5 |
| typed-scan | 43.4 | 42.2 | 41.0 | 19.3 |

The host order rotates each round. The workload clock uses Date.now().
Zero denotes a result below the timer's resolution. The isolated phases
exclude setup from work time. Launch time and memory measurements include
setup. Each process checks the expected result before the host records
its time. Memory is sampled 100 ms later with the data retained. PSS
accounts for shared pages proportionally. The peak column uses the larger
of the kernel RSS high-water mark and the observed RSS.

The shell executable grew from 9,668,472 to 9,701,048 bytes (+0.34%).
WusRT grew from 33,634,320 to 33,663,384 bytes (+0.09%).

## Allocation and native coverage

A numeric-only push loop exposed the cost of building native call frames.
In a diagnostic build, pushing 100,000 integers allocated 100,010 GC objects.
Sharing the empty code block of the VM's initial frame reduced that count to
10. Calls still get individual frames, environments, realms and program
counters. The same change applies to native construction.

For 100,000 retained records followed by a read pass, the diagnostic counts
fell from 200,023 allocations (33,601,288 bytes, 25 collections) to 100,020
(9,600,568 bytes, 7 collections). In one paired observation the collector
took 100.3 and 23.4 ms respectively. These counters cover GC allocations
during evaluation, excluding setup and allocations outside the collector.
The diagnostic builds use the optimized test profile with GC statistics.
All performance tables use separate release builds with normal tier selection.

The JIT lowers straight-line counted loops from the shared structure map.
The supported creation pattern appends a fixed-key literal to a dense array
using the original push method. The GC still allocates each distinct object.
While the fresh objects are exclusively borrowed, x64 code initializes up
to 16 tagged integer slots from constants, the index or a single add,
subtract or multiply by a constant. The VM publishes the completed batch
after checking the dense array and its prototype chain.

The reduction kernel checks a shared shape and own integer slots, loads up
to four fields directly and evaluates the arithmetic in source order.
Record batches require the 64-bit NaN-boxed representation. A separate
kernel sums nine numeric typed array kinds with a positive constant stride.
It validates the intrinsic length accessor and the current non-shared
buffer, including byte offset and live view bounds. Unsupported patterns
use existing execution paths. A guard miss resumes at the VM loop step
without replaying published work. These paths are JIT-only. AOT remains
Inferno-only with tiering disabled.

### Pinned backend checks

[All 72 cases](measurements/native-batch-tiers.csv) verified both the
JavaScript checksum and nonzero work in the selected backend. The record cases run both at script scope and inside an ordinary
function, with identical counts in both scopes. The table
counts completed native iterations. Interpreter warm-up, guards and
remainders account for the difference from the full workload.

| Backend | Record writes / 100,000 | Rows read / 100,000 | Page reads / 4,096 | Stride-64 reads / 262,144 |
| --- | ---: | ---: | ---: | ---: |
| SnakeDance | 99,897 | 98,873 | 4,062 | 262,107 |
| Graviton | 99,896 | 98,872 | 4,062 | 262,106 |
| Inferno | 99,896 | 98,872 | 4,060 | 262,104 |

SnakeDance emits a single row per trip. Graviton uses two rows and hoists
field offsets. Inferno processes four rows and folds the lane offset into
index expressions. The emitters share the same batch lowering and safety
checks. The pinned checks establish execution coverage. They do not rank
the speed of the three tiers.

### Why function-local reductions needed a second pass

The [first runtime comparison](measurements/native-batch-runtime-pilot.csv)
after adding native stores still took
39 ms to read 100,000 rows in WusRT. That pilot used the changes in
`6093cfdd` before a lint-only reordering of named initializers.
A matching function wrapper showed
12 failed attempts and zero native iterations. The existing Number path
projects complete columns and rejects arrays over 65,536 rows. The
function also copies its local accumulator to a temporary register and
back, unlike a script-level lexical binding. The new selection check
lets the bounded record path handle this case and validates both copies.
Shorter inputs can still use the Number path. The limit on full-column
projection is unchanged.

## Reproduction

Use Linux x86-64 and the [same peer builds](process-memory.md#reproduction).
The test machine used logical CPU 2 on an Intel Core Ultra 9 185H.
Build and save the binaries separately for the baseline (`d79e23a9`),
the code block cache alone (`90774281`, shell only) and the final JIT
(`3e237fda`). The verification driver and probe are at `da2891e8`.

```sh
cargo build --locked --release -p boa_engine --features jit --example memory_shell
cargo build --locked --release -p wusrt
cargo build --locked --profile test -p boa_engine \
    --features jit,jit-number-bench,gc-stats --example probe_records
taskset -c 2 python3 -B benches/verify_native_batches.py target/debug/examples/probe_records > tiers.csv

taskset -c 2 python3 -B benches/compare_memory.py --timing --rounds 6 \
    --wustite-before ./before --wustite-cache ./cache --wustite ./final \
    --v8 d8 --jsc /usr/lib/webkitgtk-6.0/jsc --spidermonkey js140 \
    --case typed --case typed-alloc --case typed-fill --case typed-read \
    --case objects --case objects-build --case objects-read --case objects-wide \
    --case churn --case json-parse --case typed-scan > engines.csv
taskset -c 2 python3 -B benches/compare_memory.py --timing --rounds 4 \
    --wusrt-before ./wrt-before --wusrt ./wrt-final --node node --bun bun \
    --case typed --case objects --case objects-build --case objects-read \
    --case objects-wide --case churn --case json-parse --case typed-scan > runtimes.csv
```
