# Direct JSON parsing and compact object storage

The [follow-up comparison](typed-array-object-performance.md) covers
bulk typed array fill, fixed-key object literals and indexed reads.

On this host, parsing a 20,000-record array took **13 ms**, down from
174.5 ms. Peak RSS fell **78%** from 65.3 to 14.1 MiB. The intermediate
build accounts for most of both changes. Compact storage had a clearer
effect on retained three-field objects, saving 3.8 MiB for 100,000 records.

## Wustite before and after

Cells show **work time in ms · checkpoint PSS in MiB / peak RSS in MiB**.
Each number is a median over six fresh processes per host. The
[432 engine samples](measurements/json-object-engines.csv) include
the launch-to-result timings and all twelve cases.

The JSON input holds 20,000 three-field records in 740,001 ASCII characters.
`json-text` constructs only the text. `json-parse` also parses it, checks
the length and two fields and retains both text and rows. `json` visits
all rows. `json-batches` instead parses 2,000 ten-record arrays, checks
fields on each iteration and keeps only the input text. The large-array
cases include input construction in the measured time.

| Case | Before | Reader only | Wustite |
| --- | ---: | ---: | ---: |
| empty | 0 · 7.0 / 9.3 | 0 · 7.0 / 9.3 | 0 · 6.8 / 9.1 |
| json-text | 1.5 · 7.8 / 11.2 | 1.5 · 7.7 / 11.1 | 1 · 7.7 / 11.1 |
| json-parse | 174.5 · 15.9 / 65.3 | 14 · 12.9 / 15.2 | 13 · 11.9 / 14.1 |
| json | 216 · 15.4 / 65.3 | 57 · 15.2 / 17.5 | 54 · 13.9 / 16.2 |
| json-batches | 162 · 14.6 / 16.9 | 15 · 9.5 / 11.8 | 14 · 9.3 / 11.6 |
| objects10k | 17.5 · 9.8 / 12.1 | 18 · 9.5 / 11.8 | 17 · 9.3 / 11.6 |
| objects | 215 · 28.6 / 31.1 | 213.5 · 28.4 / 30.9 | 211 · 24.8 / 27.3 |
| objects-wide | 265.5 · 32.6 / 35.1 | 261.5 · 32.3 / 34.8 | 270 · 32.6 / 35.1 |
| churn | 122 · 10.2 / 12.5 | 120 · 10.0 / 12.3 | 116.5 · 9.8 / 12.1 |
| statistics | 13 · 11.4 / 14.0 | 12.5 · 11.2 / 13.7 | 13 · 11.2 / 13.7 |
| functions | 3 · 8.5 / 10.9 | 3 · 8.5 / 10.9 | 3 · 8.3 / 10.8 |
| typed | 1315.5 · 25.0 / 27.3 | 1293.5 · 25.0 / 27.3 | 1290.5 · 24.9 / 27.2 |

The parse-only time ranged from 174 to 177 ms before the change and
was 13 ms in all six final runs. Launch to first verified result fell
from 177.2 to 15.5 ms. Parsing plus traversal improved fourfold. A
41 ms difference remains between the two final workloads. The extra
work includes iteration, property reads, conversion and addition.

Growing from 10,000 to 100,000 live three-field objects added about
15.5 MiB of PSS after the change, down from 18.8 MiB. The extra array
capacity, heap fragmentation and GC state all count toward this delta.
The five-field run used essentially the same memory as before and took
1.7% longer (269–273 ms versus 263–267 ms).

A [pilot run](measurements/json-object-wide-pilot.csv) caught a regression
on 100,000 five-field objects. At `1633dc49`, all overflow slots went
into a `ThinVec`, even for objects with no integer keys. Median PSS rose
from 32.5 to 34.2 MiB. That CSV uses `wustite` for the intermediate
layout. The final layout defers the mixed representation until the first
index is stored.

## Standalone peers

The same six rotations include the standalone V8, JavaScriptCore and
SpiderMonkey shells. Cells use the same time · PSS / peak RSS units.

| Case | Wustite | V8 | JSC | SpiderMonkey |
| --- | ---: | ---: | ---: | ---: |
| json-parse | 13 · 11.9 / 14.1 | 3.5 · 17.0 / 19.6 | 3 · 37.7 / 52.4 | 5 · 14.8 / 19.4 |
| json | 54 · 13.9 / 16.2 | 6 · 22.1 / 24.7 | 6 · 41.3 / 55.9 | 8 · 16.7 / 21.4 |
| json-batches | 14 · 9.3 / 11.6 | 4 · 20.1 / 22.7 | 3.5 · 41.1 / 53.9 | 3.5 · 13.4 / 18.0 |
| objects | 211 · 24.8 / 27.3 | 14 · 31.0 / 33.8 | 15.5 · 52.4 / 65.2 | 10.5 · 20.3 / 24.9 |
| objects-wide | 270 · 32.6 / 35.1 | 15 · 32.0 / 34.8 | 15 · 52.5 / 65.3 | 11 · 23.3 / 27.9 |
| churn | 116.5 · 9.8 / 12.1 | 8 · 27.8 / 30.5 | 13 · 49.3 / 63.3 | 8.5 · 20.2 / 24.9 |
| statistics | 13 · 11.2 / 13.7 | 6.5 · 25.5 / 28.1 | 15 · 46.0 / 62.7 | 7 · 13.7 / 18.4 |
| functions | 3 · 8.3 / 10.8 | 43.5 · 20.5 / 23.1 | 93.5 · 43.7 / 56.3 | 32 · 19.1 / 23.7 |
| typed | 1290.5 · 24.9 / 27.2 | 5 · 36.3 / 38.9 | 5 · 54.8 / 67.5 | 4 · 29.1 / 33.8 |

Wustite had the lowest process PSS and peak RSS on these JSON cases.
The other shells still spent less time in the workload. For the large
parse, the peer range was 3–5 ms. Including process launch changed the
ordering to V8 (12.4 ms), Wustite (15.5 ms), SpiderMonkey (19.1 ms)
and JSC (20.1 ms). A larger gap remains in constructing
and reading 100,000 objects, where the peers took 10.5–15.5 ms on
the three-field workload. SpiderMonkey also retained less memory there.

The unrelated `typed` control fills 16 MiB and reads back one byte
per page. It took 1,290.5 ms on Wustite and 4–5 ms on the other shells.
That gap predates these changes. The loop-heavy `functions` case went
the other way. Neither control predicts overall application performance.

## Runtimes

Four launches per host and case, [192 runtime samples](measurements/json-object-runtimes.csv).
Cells use the same time · PSS / peak RSS units.

| Case | WusRT before | WusRT | Node.js | Bun |
| --- | ---: | ---: | ---: | ---: |
| empty | 0 · 16.7 / 19.2 | 0 · 16.8 / 19.3 | 0 · 20.1 / 51.4 | 0 · 13.1 / 15.7 |
| json-text | 1 · 17.6 / 21.3 | 1.5 · 17.6 / 21.2 | 0 · 20.2 / 51.3 | 0 · 13.1 / 15.6 |
| json-parse | 178.5 · 24.5 / 75.9 | 15 · 20.5 / 23.5 | 7 · 23.4 / 55.0 | 3 · 16.3 / 18.9 |
| json | 226 · 23.1 / 75.4 | 60 · 22.6 / 25.1 | 10 · 25.9 / 60.0 | 4 · 19.9 / 22.6 |
| json-batches | 26 · 18.8 / 21.4 | 15 · 17.2 / 19.8 | 6 · 22.2 / 56.4 | 3 · 16.4 / 19.0 |
| objects10k | 17.5 · 18.4 / 21.0 | 17 · 18.0 / 20.5 | 3 · 22.5 / 56.4 | 1 · 15.3 / 17.9 |
| objects | 225 · 37.4 / 40.0 | 218 · 33.9 / 36.4 | 21.5 · 33.5 / 70.7 | 7.5 · 25.0 / 28.3 |
| objects-wide | 272 · 41.1 / 43.6 | 284 · 41.5 / 44.0 | 27 · 37.5 / 75.0 | 9.5 · 26.7 / 29.9 |
| churn | 143.5 · 19.1 / 21.7 | 134.5 · 18.4 / 20.9 | 12.5 · 26.9 / 64.5 | 8.5 · 25.8 / 29.3 |
| statistics | 16.5 · 20.4 / 23.0 | 17 · 20.2 / 22.8 | 5.5 · 24.2 / 62.1 | 6.5 · 21.7 / 24.5 |
| functions | 3 · 18.3 / 20.9 | 4 · 17.9 / 20.4 | 68 · 24.9 / 62.1 | 26.5 · 16.9 / 19.5 |
| typed | 1300.5 · 33.1 / 35.6 | 1323.5 · 32.9 / 35.5 | 4.5 · 37.0 / 70.7 | 10.5 · 30.2 / 32.8 |

WusRT's peak RSS fell by 52.4 MiB on the large parse. Time from launch
through the verified result fell from 216.6 to 52.3 ms. The corresponding
times were 38.0 ms for Node.js and 6.6 ms for Bun. WusRT's repeated
small-array parse started from a faster baseline than the standalone
shell and improved from 26 to 15 ms. The five-field workload still
cost an extra 12 ms and about 0.4 MiB PSS compared with the old WusRT.

## OpenTerMu

Three launches per host, [27 screen samples](measurements/json-object-opentermu.csv).
Cells show **PSS / peak RSS in MiB**. The driver opens the unmodified
application in a 100 × 28 terminal, verifies home, empty queue and lyrics
text, checks for child processes and quits. These runs use normal CPU
affinity and cover idle screens without media playback or search.

| Screen | WusRT before | WusRT | Bun |
| --- | ---: | ---: | ---: |
| home | 86.0 / 88.8 | 86.3 / 89.0 | 56.5 / 63.7 |
| queue | 86.0 / 88.8 | 86.3 / 89.1 | 56.2 / 63.7 |
| lyrics | 86.1 / 88.9 | 86.3 / 89.1 | 56.2 / 63.7 |

The home-screen PSS medians differed by 0.3 MiB between WusRT builds.
These three launches per host show no material idle-memory saving for
this application. The gap to Bun was about 30 MiB on each screen.
The samples include the module loader, native renderer and other runtime
state. They do not identify which subsystem accounts for the gap.

## Implementation and scope

The [JSON reader](../core/engine/src/builtins/json/parse.rs) scans the input
string directly and builds values in the current realm. It uses an explicit
stack for arrays and objects. Ordinary objects follow the existing shared
shape transitions, including when the key is `__proto__`. A callable
[reviver](../core/engine/src/builtins/json/parse/revive.rs) opts into a
postorder record table for source tracking. The measured scripts use no
reviver. The guarded JIT path reuses this reader.

With 8-byte values on this x86-64 build, [object storage](../core/engine/src/object/storage.rs)
keeps up to three named slots inline on ordinary records. Accessors can use
two slots. Arrays can store their length alongside indexed elements. Wide
named records use the space for a `Vec` header.
Mixed records keep their named slots in a `ThinVec` alongside dense or
sparse elements. All representations present named values in the same
shape order. The Rust size of `PropertyMap` fell from 56 to 48
bytes. The enclosing `Object<OrdinaryObject>` fell from 72 to 64 bytes,
including that map. These figures exclude GC metadata, allocator overhead
and out-of-line allocations.

## Measurement and reproduction

Use the [same host and peer versions](process-memory.md#reproduction) as
the earlier study. Build each executable separately with the workspace
release settings. Save the binaries under distinct names outside the
build directory. Use `b5d8f125` for the baseline, `118bed92` for the reader
alone and `1d18603a` for the final layout. WusRT uses the first and last
versions. All Wustite shells here enable JIT.

```sh
cargo build --locked --release -p boa_engine --features jit --example memory_shell
cargo build --locked --release -p wusrt

taskset -c 2 python3 -B benches/compare_memory.py --rounds 6 --timing \
    --wustite-before ./before --wustite-json ./json --wustite ./after \
    --v8 d8 --jsc /usr/lib/webkitgtk-6.0/jsc --spidermonkey js140 > engines.csv
taskset -c 2 python3 -B benches/compare_memory.py --rounds 4 --timing \
    --wusrt-before ./wrt-before --wusrt ./wrt-after --node node --bun bun > runtimes.csv
python3 -B benches/compare_opentermu_memory.py /path/to/opentermu --rounds 3 \
    --wusrt-before ./wrt-before --wusrt ./wrt-after --bun bun > opentermu.csv
```

Each synthetic run starts a fresh process on logical CPU 2. Launch order
rotates each round. This limits background compiler threads as well as
the foreground script. The results describe single-core cold runs.
`work_ms` uses the difference of two JS `Date.now()` readings around the
workload, including input creation and checksum calculation. Its 1 ms
resolution makes small differences unreliable. `ready_ns` uses the parent
process monotonic clock from launch through the first result, including
startup, script loading, verification and output. The child throws on a
wrong checksum. Waiting for the memory sample and process exit is outside
both timers.

PSS apportions shared resident pages across processes. It was sampled
100 ms after the result, with the workload roots retained and no forced
GC. Peak RSS is the larger of the process high-water mark and sampled
RSS through this checkpoint. It includes shared pages at full weight.
Compare like columns across hosts. The [original methodology](process-memory.md)
describes the other workloads and Linux counters. The five-field case
adds two more named values to every retained object and reads the same
three fields as the three-field case.

The existing Wustite and WusRT binaries and the new builds were copied
to the same temporary filesystem for the comparison. On this host the
shell executable went from 10,054,200 to 9,655,136 bytes and WusRT from
33,994,376 to 33,609,344 bytes. File sizes measure a different cost from
resident memory. Each peer ran from its own existing installation.
