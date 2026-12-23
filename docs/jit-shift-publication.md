# Variable shifts, dense array results and binary size

These Linux x86-64 measurements compare `af3a21aa` with `9aca582d`.
The size comparison also includes `b6a6dbe7`, immediately before
[integer specialization](jit-codegen.md#measurements).
The tests used an Intel Core Ultra 9 185H with CPU affinity set to CPU 2.
The benchmarks ran after the builds finished. Frequency was uncontrolled.

## Size

Default WusRT release builds include all three JIT tiers. Each revision
used the same lockfile, rustc 1.100.1, ThinLTO, one codegen unit and stripped
symbols. The WusRT executable and the text emitted by Inferno are separate
measurements. The latter is a sum across the ten loops in
[profile_codegen.py](../benches/profile_codegen.py), including guards,
checked paths and literal pools. The last column adds AOT metadata.

| Revision | wrt bytes | ELF .text bytes | Inferno text bytes | Ten AOT files, bytes |
|---|---:|---:|---:|---:|
| Before integer specialization | 33,855,848 | 14,218,097 | 3,750 | 6,796 |
| Integer specialization | 33,868,648 | 14,226,289 | 4,084 | 7,130 |
| Shifts and callback publication | 33,872,744 | 14,230,385 | 4,311 | 7,357 |

The integer changes added 12,800 bytes to wrt. This round added another
4,096 bytes (0.0121%), for a cumulative 16,896 bytes (0.0499%). File
and section sizes reflect linker layout and alignment as well as code.

Only the variable-shift image grew in the last step. Its text went
from 308 to 535 bytes. The new fast path runs 17 instructions in its
inner loop, down from 36. It reads the shift count directly from EAX,
uses SHRX, SHLX and SARX, and eliminates six checked double-to-integer
conversions per iteration. The checked loop remains available to finish
each batch. Regenerate previous AOT files for format version 7.

## Variable shifts

The loop evaluates `s+=(-17>>>i)+(i<<i)+(-123>>i)`. Each figure is the
median of five counter differences divided by the extra 12 million
iterations, using the [previous methodology](jit-codegen-profile.md).
The pinned runs verified the result and tier and had zero bailouts.
See [raw counters](measurements/jit-shift-counters-cpu2.csv).

| Emitter | User cycles per iteration | Instructions | Branches |
|---|---:|---:|---:|
| SnakeDance | 10.54 → 9.66 | 40.05 → 37.05 | 8.01 → 7.01 |
| Graviton | 10.35 → 9.30 | 37.05 → 34.05 | 8.01 → 7.01 |
| Inferno | 10.41 → 3.89 | 36.05 → 17.05 | 8.01 → 1.01 |

## Dense array results

The [callback benchmark](../benches/compare_batches.py) alternated the
two builds in seven pairs of fresh processes per case. Each cell gives
median milliseconds inside the JS call, including array creation, callback
compilation, output allocation and GC. The two columns do different
amounts of work. Compare before and after within each cell.
See [raw timings and process minor faults](measurements/jit-callback-publication-cpu2.csv).

| Operation | 4,096 elements × 6,000 calls | 65,535 elements × 700 calls |
|---|---:|---:|
| Map | 95.29 → 73.86 | 327.06 → 268.39 |
| Filter, all retained | 137.12 → 112.18 | 390.56 → 319.46 |
| Filter, half retained | 94.18 → 95.37 | 255.22 → 259.62 |
| Filter, none retained | 56.92 → 57.54 | 107.22 → 110.92 |
| Reduce | 34.78 → 33.82 | 79.97 → 79.65 |

Map and full filters improved on both sizes. Partial and empty filters
took 1–3.5% longer by these medians. Reduce serves as an ordered scalar
control. Small differences may be noise.

Map and full filters now transfer the private buffer to eligible arrays.
When at least a quarter of the input is discarded, filter copies the
compacted prefix to a smaller allocation. A trial that kept the original
allocation for 32,768 of 65,535 elements saw about 91,300 process minor
faults over 700 calls. The final version saw 46,144. Keeping unused
capacity can outweigh the benefit of avoiding a copy.

In three separate 2,500-call map profiles per build, `Array::publish_numbers`
accounted for 55.0% (24,500/44,548) before and 0.12% (33/26,961) after of user cycle samples. The share includes unresolved
samples in its denominator. Compiler inlining and changes in the total
sample count affect attribution. Use the call timings for elapsed cost.
These synthetic loops cannot predict a whole application's speedup.

## Reproduction

Build each revision in its own checkout. Record the executable size and
section sizes before building the benchmark example with the settings in
[the profiling guide](jit-codegen-profile.md#reproduction). Save those
two example executables as `$before` and `$after`. Use each example's
`compile` command on the ten generated loop sources for the image sizes.
The little-endian u32 at offset 12 records text length.

```bash
cargo build --offline --locked --release -p wusrt
stat -c %s target/release/wrt
size -A target/release/wrt
python3 -B benches/compare_batches.py "$before" "$after" --size 4096 --steps 6000
python3 -B benches/compare_batches.py "$before" "$after"
python3 -B benches/profile_codegen.py "$before" > before.csv
python3 -B benches/profile_codegen.py "$after" > after.csv
python3 -B benches/profile_codegen.py --summarize before.csv
python3 -B benches/profile_codegen.py --summarize after.csv
```
