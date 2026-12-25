# Typed array fill and object literal performance

See the [follow-up on native record and typed array loops](native-record-batches.md) for updated measurements.

The 16 MiB Uint8Array workload dropped from **1,282 to 9 ms**.
The intermediate build with only bulk fill already reached 9 ms.
The fill phase fell from 1,279 to 1 ms, while the allocation and
page-read phases remained at 3 and 5 ms respectively. The peer shells
reported 0 ms for allocation and 4 ms for fill. They also had much lower
PSS before the fill than afterwards. This is consistent with deferred
page allocation. Compare the combined workload when assessing the gap.

Three-field record construction and traversal fell from **221 to
166.5 ms**. The isolated construction phase fell from 165 to 121 ms
and the read loop from 55 to 46.5 ms. This still leaves a large gap
to the 10.5–15.5 ms peer range for the combined workload.

## Standalone engines

The tables show medians from six launches per case and shell.
[360 raw samples](measurements/typed-object-engines.csv) include
the isolated phases and the original complete workloads.

**JavaScript work time in ms**

| Case | Before | Fill only | Wustite | V8 | JSC | SpiderMonkey |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| typed | 1282 | 9 | 9 | 5 | 5 | 4 |
| typed-alloc | 3 | 3 | 3 | 0 | 0 | 0 |
| typed-fill | 1279 | 1 | 1 | 4 | 4 | 4 |
| typed-read | 5 | 5 | 5 | 1 | 2 | 1 |
| objects | 221 | 221.5 | 166.5 | 15.5 | 14.5 | 10.5 |
| objects-build | 165 | 167.5 | 121 | 7.5 | 12 | 6 |
| objects-read | 55 | 53.5 | 46.5 | 8 | 3 | 5 |
| objects-wide | 283 | 287 | 178.5 | 15.5 | 15.5 | 11.5 |
| churn | 120.5 | 121.5 | 79 | 8 | 13 | 9.5 |
| json-parse | 14 | 13.5 | 14 | 4 | 2 | 5 |

Launch through first verified result took 11.1 ms for Wustite,
14.2 ms for V8, 23.2 ms for JSC and 18.8 ms for SpiderMonkey on
`typed`. These times include the different shell startup costs.

**Process memory in MiB, PSS / peak RSS**

| Case | Before | Fill only | Wustite | V8 | JSC | SpiderMonkey |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| typed | 25.0 / 27.3 | 25.0 / 27.2 | 25.0 / 27.3 | 35.7 / 38.3 | 54.8 / 67.5 | 29.2 / 33.8 |
| typed-alloc | 23.1 / 25.4 | 23.0 / 25.3 | 23.1 / 25.4 | 15.1 / 17.7 | 37.2 / 50.0 | 11.7 / 16.3 |
| typed-fill | 23.1 / 25.4 | 23.2 / 25.5 | 23.3 / 25.5 | 31.3 / 33.8 | 53.3 / 66.1 | 27.6 / 32.3 |
| typed-read | 24.9 / 27.2 | 25.0 / 27.3 | 25.1 / 27.4 | 34.7 / 37.3 | 54.8 / 67.6 | 29.2 / 33.7 |
| objects | 24.8 / 27.3 | 24.9 / 27.4 | 24.8 / 27.3 | 30.8 / 33.8 | 52.5 / 65.3 | 20.3 / 25.0 |
| objects-build | 24.8 / 27.0 | 24.8 / 27.0 | 24.7 / 27.0 | 29.7 / 32.5 | 52.5 / 65.3 | 20.1 / 24.8 |
| objects-read | 24.8 / 27.2 | 24.9 / 27.4 | 24.8 / 27.3 | 30.9 / 33.9 | 52.5 / 65.3 | 20.2 / 24.8 |
| objects-wide | 32.6 / 35.1 | 32.5 / 35.0 | 29.3 / 31.8 | 33.7 / 36.5 | 52.5 / 65.3 | 23.3 / 27.9 |
| churn | 9.8 / 12.1 | 9.8 / 12.1 | 9.8 / 12.1 | 28.2 / 30.9 | 49.3 / 64.2 | 20.7 / 25.3 |
| json-parse | 11.9 / 14.2 | 11.9 / 14.2 | 11.9 / 14.2 | 16.9 / 19.5 | 37.7 / 52.4 | 14.8 / 19.5 |

The five-field case dropped from 283 to 178.5 ms and from 32.6 to
29.3 MiB PSS. Knowing the number of slots upfront lets the engine
allocate the final vector directly. For three fields the slots were
already inline. Process memory stayed nearly flat there and on
`typed`.

## Runtimes

The tables show medians from four fresh launches per case and runtime.
The [112 raw samples](measurements/typed-object-runtimes.csv) also
record launch through first verified result.

**JavaScript work time in ms**

| Case | WusRT before | WusRT | Node.js | Bun |
| --- | ---: | ---: | ---: | ---: |
| typed | 1374.5 | 4.5 | 5 | 11.5 |
| objects | 222.5 | 175 | 24 | 8 |
| objects-build | 171.5 | 130 | 16 | 6 |
| objects-read | 51 | 43.5 | 11.5 | 3 |
| objects-wide | 289.5 | 186.5 | 27.5 | 9.5 |
| churn | 134.5 | 97.5 | 10 | 8.5 |
| json-parse | 15.5 | 15.5 | 7 | 2 |

**Process memory in MiB, PSS / peak RSS**

| Case | WusRT before | WusRT | Node.js | Bun |
| --- | ---: | ---: | ---: | ---: |
| typed | 32.8 / 35.3 | 32.9 / 35.5 | 37.0 / 70.8 | 30.2 / 32.8 |
| objects | 33.8 / 36.3 | 33.9 / 36.5 | 34.2 / 73.0 | 24.9 / 28.3 |
| objects-build | 33.3 / 35.9 | 33.8 / 36.3 | 32.9 / 70.1 | 24.0 / 27.2 |
| objects-read | 33.5 / 36.1 | 33.6 / 36.1 | 35.4 / 72.9 | 24.7 / 27.8 |
| objects-wide | 41.3 / 43.8 | 38.3 / 40.8 | 37.2 / 74.5 | 26.6 / 30.0 |
| churn | 18.5 / 21.1 | 18.6 / 21.1 | 27.2 / 64.5 | 25.8 / 29.3 |
| json-parse | 20.5 / 23.5 | 20.6 / 23.6 | 23.6 / 54.9 | 16.2 / 18.9 |

WusRT took 4–5 ms on the combined typed array case. The 0.5 ms
difference between the WusRT and Node.js medians is below the 1 ms
clock resolution. Including startup and result reporting, the medians
were 43.6 ms for WusRT, 38.1 ms for Node.js and 16.4 ms for Bun.
The standalone shell and WusRT run different hosts with different
default features. Their timings do not isolate the cost of the runtime.

The three-field workload improved by 21% in WusRT and the five-field
workload improved by 36%. The latter also used about 3 MiB less PSS.
JSON parse medians were unchanged in both Wustite and WusRT.

The release shell grew from 9,655,136 to 9,668,472 bytes and the WusRT
executable grew from 33,609,344 to 33,634,320 bytes. Both increases
were below 0.2%.

## How to read the timings

Each sample is a fresh Linux process on logical CPU 2. Launch order
rotates by round. The driver checks the JS result and the process exit.
Work time uses JS `Date.now()` at 1 ms resolution. A zero is below the
timer's resolution. Independent launches can differ in warmup, page
faults and GC activity, so component medians need not add up to the
combined time. The CSV also includes `ready_ns`, a monotonic measurement
from before launch through receipt of the verified result.

- `typed` allocates a 16 MiB Uint8Array, fills it with 37 and sums one
  byte per 4 KiB page. The three phase cases time allocation with a
  length and first-byte check, fill with two endpoint checks, or the
  4,096 reads. The setup for each phase runs before its JS timer.
  Separate phases may charge zero initialization and first-touch costs
  differently across hosts.
- `objects` constructs and pushes 100,000 records and sums an expression
  using three fields. `objects-build` times construction and pushes with
  a small result check. `objects-read` starts its timer after the array
  has been built. The read time includes loop control, array indexing,
  named loads and arithmetic. `objects-wide` stores five fields and
  reads the same three.
- `churn` creates ten batches of 10,000 temporary records. `json-parse`
  retains a 740,001-character input and its 20,000 parsed records.
  The [previous study](json-object-memory.md) describes both cases.

Memory tables report **PSS / peak RSS in MiB**. PSS apportions shared
pages and is sampled 100 ms after the result. Peak RSS includes the
high-water mark through the sample. Both include setup even for isolated
phases. No explicit GC was requested.

## What changed

The old [TypedArray fill implementation](../core/engine/src/builtins/typed_array/builtin.rs)
issued a generic property set for every index. For 16 MiB of bytes that
meant 16,777,216 dispatches through the integer-indexed exotic object,
including element conversion, buffer access and index validation. The
new implementation converts the element once, evaluates start and end in
order, then checks the buffer again in case a conversion resized or
detached it. For ordinary buffers it fills fixed-size native-endian
chunks. Shared buffers keep one atomic store per element. Timing a
private byte buffer does not measure shared or wider element throughput.

Differential tests also exposed an existing conversion problem.
Converting a large finite value such as `1e34` to `i64` saturated before
the reduction modulo 256 or 65,536. The [narrow conversions](../core/engine/src/value/mod.rs)
now take the low bits of the engine's JS ToInt32 result. This also covers
individual stores. Clamped bytes retain their separate rounding rules.

For [object literals](../core/engine/src/bytecompiler/expression/object_literal.rs)
with 1–16 distinct, static, non-index data keys, the compiler evaluates
values in source order and emits one `StoreObjectLiteral`. A weak cache
of the final shared shape checks the realm's object prototype before
reuse. The limit bounds temporary registers and duplicate checks.
Computed keys, methods, accessors, spreads, indexed or duplicate keys
and prototype definitions keep the general path. The mixed JIT uses
the same VM operation. [Inferno AOT](inferno-aot.md) images now use
format 8 and older images need regeneration.

Named reads defer receiver copies until a getter or slow lookup needs
one. The VM and mixed JIT share a guarded integer-index read. A missing
dense element falls back to prototype lookup. An invalid typed index
yields undefined. Dense stack operations read the length slot only
after verifying the array template and keep the inherited-index checks
for pushes. These are shared runtime changes. They do not establish a
speedup specific to one native code generator.

## Reproduction

Use the [previous comparison's host and peer builds](process-memory.md#reproduction).
Build each package separately at `f3ece629` (before), `88f853e9` (fill only,
shell only) and `a25239b7` (final). Copy each executable to a distinct
path before rebuilding. The driver is at `e48f16c4`.

```sh
cargo build --locked --release -p boa_engine --features jit --example memory_shell
cargo build --locked --release -p wusrt

taskset -c 2 python3 -B benches/compare_memory.py --timing --rounds 6 \
    --wustite-before ./before --wustite-fill ./fill --wustite ./final \
    --v8 d8 --jsc /usr/lib/webkitgtk-6.0/jsc --spidermonkey js140 \
    --case typed --case typed-alloc --case typed-fill --case typed-read \
    --case objects --case objects-build --case objects-read --case objects-wide \
    --case churn --case json-parse > engines.csv
taskset -c 2 python3 -B benches/compare_memory.py --timing --rounds 4 \
    --wusrt-before ./wrt-before --wusrt ./wrt-final --node node --bun bun \
    --case typed --case objects --case objects-build --case objects-read \
    --case objects-wide --case churn --case json-parse > runtimes.csv
```
