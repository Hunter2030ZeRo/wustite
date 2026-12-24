# Sharing guards across numeric paths on Linux x86-64

This builds on [linked numeric paths](jit-linked-traces.md). The three JIT
tiers consume the same structure maps. The changes apply to synchronous
JIT dispatch. Inferno-only AOT continues to bypass tracing and promotion.

## What changed

1. Consecutive named reads can share one receiver borrow and shape check.
   Different registers have to hold the same object. Each new property
   still goes through its PIC and data descriptor guard. A repeat of a
   validated name in that group can reuse the value. Each entry starts
   fresh. Getters, proxies and nonnumeric values fall back to the VM.
2. An ordinary numeric wrapper can inline up to three calls to one leaf
   supplied as a callback or captured binding. The compiler uses a
   straight-line subset with up to three arguments per inner call, at
   most 24 registers and 32 decoded instructions per function. It models
   argument pushes as SSA values. Entry checks both functions' code
   identities, the projected stack and recursion limits, and live inputs
   including captured numbers. No partial writes become visible on failure.
3. Two recorded arms with complementary guards, the same register inputs,
   destinations and path length can share one native comparison. The image
   returns a tag selecting the continuation PC. The fallback keeps separate
   traces when the arms require different inputs. This avoids speculatively
   converting values only used in the other arm.
4. A second recorder used to interrupt path dispatch after each 32-iteration
   warmup. In the two branch workloads every iteration reaches an object
   store, cancelling whole-loop integer recording. A scan now tracks the
   furthest possible forward jump within the loop. An effect that no earlier
   jump can skip rules out this attempt. The Number and mixed compilers
   retain their own eligibility checks. A cold arm with a skippable effect
   can still coexist with an integer trace.

## First-call timing

Each [CSV row](measurements/jit-guards-cpu2.csv) times one fresh process's
first invocation of a function with 100,000 iterations. The time includes
compilation during the call and excludes process startup and source loading.
Runs rotated the eight configurations 16 times on logical CPU 2 of an
Intel Core Ultra 9 185H. Node.js 26.15.1 supplied reference results for
all 14 cases. All 1,792 calls matched. Blank counters were unavailable.
The three rightmost CSV columns count committed path executions by tier
in the inspected function, excluding other functions and whole-loop code.

The first five columns show successive adaptive builds. Final includes the
recording eligibility check. The last three pin the final implementation
to each backend. Entries are medians in milliseconds.

| Case | Before | Grouped | Nested | Paired | Final | SnakeDance | Graviton | Inferno |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| call-store | 0.444 | 0.441 | 0.457 | 0.449 | 0.445 | 0.456 | 0.315 | 0.319 |
| call-local | 0.301 | 0.289 | 0.312 | 0.297 | 0.302 | 0.301 | 0.283 | 0.295 |
| inline-store | 0.362 | 0.355 | 0.371 | 0.371 | 0.362 | 0.365 | 0.296 | 0.294 |
| inline-local | 0.275 | 0.263 | 0.282 | 0.271 | 0.267 | 0.270 | 0.268 | 0.297 |
| dense | 29.737 | 29.957 | 29.784 | 29.707 | 28.800 | 29.544 | 29.814 | 29.834 |
| repeated | 27.967 | 27.583 | 27.873 | 27.937 | 27.398 | 27.788 | 27.771 | 28.195 |
| short | 29.348 | 29.088 | 28.518 | 29.634 | 28.144 | 28.674 | 28.757 | 29.203 |
| branch | 22.178 | 22.062 | 21.868 | 22.322 | 20.435 | 20.816 | 20.373 | 20.576 |
| callee | 16.911 | 16.778 | 16.923 | 17.078 | 17.295 | 17.488 | 17.359 | 17.297 |
| fields | 21.668 | 21.860 | 21.779 | 22.020 | 21.908 | 21.704 | 21.911 | 21.791 |
| multi | 26.262 | 22.898 | 23.007 | 23.534 | 23.101 | 23.255 | 23.111 | 22.940 |
| alternating | 27.082 | 26.679 | 26.924 | 26.226 | 23.972 | 24.100 | 24.129 | 24.083 |
| nested | 52.525 | 49.151 | 21.347 | 21.566 | 20.311 | 20.764 | 21.053 | 21.620 |
| callback | 62.509 | 60.653 | 20.479 | 19.724 | 21.198 | 19.958 | 20.074 | 20.346 |

## Reading the results

- The geometric mean of Before divided by Final is 1.19 across all
  14 functions and 1.27 across the ten path workloads after the four
  whole-loop controls. These are local microbenchmarks. They do not
  measure application throughput or compare speed against Node.js.
- The largest change occurs at a call boundary. The wrapper with a
  captured leaf ran 2.59 times as fast and the wrapper calling a callback
  twice ran 2.95 times as fast. The inspected caller went from zero native
  path transactions to 99,969. Final counted 99,969 and 199,938 inlined
  inner calls respectively. In both cases adaptive execution used
  SnakeDance for 256 entries and Graviton for 99,713.
- With two distinct fields, 199,964 committed reads needed 99,982 receiver
  checks, yet elapsed time increased 1.1%. With repeated names, 399,947
  reads needed 100,018 checks and elapsed time fell 12.0%. The original
  code checked each field separately. The single-level branched callee
  took 2.3% longer. These timings do not isolate the cause of small changes.
- Pairing alone reduced the median on alternating arms by 2.6% relative
  to Nested and increased it by 2.1% on the less frequently changing
  branch. Skipping futile whole-loop recording reduced both by a further
  8.5–8.6% relative to Paired. Paired executions on alternating arms rose
  from 96,933 to 99,964. The counters describe executed code, including
  warmup, and can overlap.
- The adaptive example executable grew from 13,874,136 to 13,880,096
  bytes under these build settings. This is a file size comparison,
  independent of the RX pages allocated at runtime.

## Reproduction

Use rustc 1.100.1 and build each revision sequentially. Copy the executable
after each build. Use the current [driver](../benches/compare_paths.py)
to compare the six saved files. The nested intermediate was built before
a Clippy pattern simplification in the corresponding commit.

| File | Revision | Features |
| --- | --- | --- |
| before | 4ea4e36e | inferno-aot |
| grouped | 4b11e3eb | inferno-aot |
| nested | 32cfd085 | inferno-aot |
| paired | 3af04c10 | inferno-aot |
| adaptive | d38444ee | inferno-aot |
| pinned | d38444ee | inferno-aot,jit-number-bench |

```sh
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
cargo build --locked --release -p boa_engine --example inferno_aot --features inferno-aot
# Save target/release/examples/inferno_aot as the corresponding file.
# Add jit-number-bench to the features for pinned.
taskset -c 2 python3 benches/compare_paths.py before grouped adaptive pinned \
    --guards nested paired --rounds 16 > samples.csv
```
