# Composed loops and synchronous path tracing

This page describes the initial path compiler. See [linked traces](jit-linked-traces.md) for the current coverage, boundaries and measurements.

## Where the combined loop lost time

The four controls in [compare_paths.py](../benches/compare_paths.py) evaluate
the same numeric expression and change two things independently. One pair
calls a small JavaScript function, the other substitutes its expression.
Each pair writes either an own field followed by a readback or a local.
All four return 5,000,050,000 for 100,000 iterations.

On the original call plus field case, admission happened at hit 5. The
mixed backend even inlined the callee. However, the structure map's
`leaf_call` recognizer rejected a store after the call, and the Number
lowerer separately excluded a store whenever a call was present. The
remaining mixed path paid for VM operations on each iteration. In the
composed build the same admission hit leads to a guarded Number batch.
The output slot can forward its latest value to a subsequent read and
commit at the batch boundary. This relies on the existing numeric sink,
alias, target and capture checks. Arbitrary setters and calls with effects
cannot be delayed this way.

## What a path covers

Synchronous VM dispatch can now record frequently executed PCs in scripts,
called functions and continuations without requiring a recognized loop.
A whole-loop recording takes precedence. Code already running inside a
native loop keeps its existing lowering. A call, heap operation, backedge
or other unsupported opcode ends the current path. The VM executes that
instruction and can record again on either side of the call boundary.

The recorder follows the executed arm of a numeric comparison. It uses the
existing structure map if materialized, otherwise decodes facts only for
the recorded PCs. It validates successors and lowers register moves,
numeric constants, addition, subtraction, multiplication, division and
four relational branches to immutable XMM definitions. Each image reads
checked Number inputs from private storage. Branch mismatches leave the
entry PC and all VM registers unchanged. An alternate image can run before
falling back to ordinary dispatch. A successful image publishes its final
register definitions and advances to the observed continuation.

The cache is local to a code block. It tracks up to 24 entry sites with
three paths each. Recording stops at 20 instructions and lowering can
split earlier to stay within 14 scalar registers. SnakeDance emits
straight-line arithmetic. Graviton can share loads and literals, and
Inferno can also reuse identical computations. Adaptive paths check for
smaller code after 256 and 4,096 successes and only replace an image
when its code shrinks. This size heuristic does not predict elapsed time.

`CodeBlock::jit_trace_stats()` reports successful native transactions,
covered bytecodes, side traces and VM exits separately from loop counters.
Counters belong to the inspected block. The callee benchmark therefore
measures end-to-end time while the printed counters describe its caller.
The unit tests inspect both blocks. Async dispatch, fuzz budgets, finite
loop limits, instruction logging and Inferno-only AOT bypass this path JIT.

## Measurement

The [648 samples](measurements/jit-paths-cpu2.csv) are first calls in
fresh processes, pinned to CPU 2 on an Intel Core Ultra 9 185H under
Linux x86-64. Each cell is the median in milliseconds over 12 rotations.
Every call runs 100,000 iterations. Timing includes warmup and compilation
inside the call, excluding process startup and source loading. Node.js
26.15.1 supplied the reference results only. Blank counter fields mean the
example did not print that metric. The last three CSV columns count native
path executions, independently of the whole-loop counters.

| Workload | Before | Composed | Adaptive | SnakeDance | Graviton | Inferno |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Call with field | 21.669 | 0.466 | 0.464 | 0.452 | 0.299 | 0.287 |
| Call with local | 0.317 | 0.317 | 0.318 | 0.285 | 0.258 | 0.274 |
| Inline with field | 0.378 | 0.378 | 0.389 | 0.348 | 0.253 | 0.269 |
| Inline with local | 0.275 | 0.279 | 0.292 | 0.252 | 0.274 | 0.255 |
| Dense arithmetic | 61.119 | 59.793 | 40.597 | 39.405 | 39.561 | 39.701 |
| Repeated products | 30.797 | 29.736 | 27.351 | 26.911 | 26.958 | 26.875 |
| Short arithmetic | 32.126 | 31.604 | 31.472 | 30.912 | 30.688 | 30.911 |
| Two branch arms | 22.448 | 21.864 | 21.545 | 21.961 | 21.442 | 21.846 |
| Small called function | 32.446 | 33.032 | 35.065 | 34.448 | 34.218 | 34.484 |

The large gain for call with field already appears in the composed build.
A separate counter check showed 99,992 mixed iterations and 99,992 inline
hits before, then 99,994 Number iterations after. No new path executions
were needed for this loop. The controls still show some overhead for
calling and storing together.

Comparing adaptive with composed isolates the path change. Dense arithmetic
took 32.1% less time and repeated products took 8.0% less. On the latter,
4,096 transactions ran on SnakeDance and 95,890 on Inferno. The branch
case installed one alternate path after eight exits. Short arithmetic
and branches changed little. The small called function took 6.2% longer.
Its caller completed no native transactions. The benchmark does not
separate callee work from dispatch overhead. These results do not establish
an overall engine speedup or a ranking against other engines.

### Reproduction

Build the example with rustc 1.100.1 at the original engine revision
(`89f1b4eb`), after composition (`d6e151c8`) and with paths (`83f681b9`).
Save each executable before building the next configuration. Build the
pinned binary at the path revision with the additional benchmark feature.
The driver checks distinct adaptive and pinned files and validates every
result and the selected tier on the path cases with caller coverage.

```sh
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
cargo build --locked --release -p boa_engine --example inferno_aot --features inferno-aot
# Copy target/release/examples/inferno_aot to before, composed or adaptive.
cargo build --locked --release -p boa_engine --example inferno_aot --features inferno-aot,jit-number-bench
cp target/release/examples/inferno_aot pinned
taskset -c 2 python3 benches/compare_paths.py before composed adaptive pinned > samples.csv
```
