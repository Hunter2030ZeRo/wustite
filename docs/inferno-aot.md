# Inferno AOT for guarded JavaScript loops

The optional `inferno-aot` feature compiles one loop at a time on Linux
x86-64 (SysV). The producer emits the same optimized native instructions
as tier 3 before the function's first call. It never needs to allocate an
executable page. The consumer can load the artifact in a fresh process.

The VM still compiles the JavaScript source to bytecode, runs the function
prologue and handles the code outside the selected loop. Only installed Inferno images run as native code in AOT mode.
Loops without images, unsupported bytecode and failed guards use the
interpreter. No runtime compilation, tier promotion or cached JIT array
callbacks are allowed in that scope.

Call `context.enable_inferno_aot_only()` before evaluating source to apply
this mode to the entire context, including initialization and later jobs.
The example does this for `compile`, `compile-hot` and `run-trusted`.
A successful `image.install(block)` also puts the block and its dynamic
callees in AOT mode even when called from a normal JIT context. A rejected
installation leaves the existing mode unchanged. The Cargo feature makes
both APIs available. Ordinary JIT contexts still use all three tiers.

The image is specific to this engine build and requires
the original function's bytecode. It cannot run as a standalone program.

## Try it

Use a private directory and a trusted source file containing an ordinary
function expression. The example evaluates the file in both processes, so
any top-level side effects will run in both. The compile command does not
call the returned function. It refuses to overwrite an existing output file.

```bash
set -euo pipefail
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
cargo build --locked --release -p boa_engine --features inferno-aot --example inferno_aot
bin=target/release/examples/inferno_aot
work=$(mktemp -d)
echo '(function(n){let i=0;while(i<n)i++;return i;})' > "$work/count.js"
"$bin" compile "$work/count.js" "$work/count.aot"
"$bin" run-trusted "$work/count.js" "$work/count.aot" 150000
"$bin" jit "$work/count.js" 150000
"$bin" interpret "$work/count.js" 150000
```

The optional last argument of `compile` is a zero-based loop index in
`CodeBlock::loop_offsets()` order. The default is 0. The runner takes a
single numeric argument. Expect `result=150000` in each mode. The AOT
run should report `aot=true iterations=[0, 0, 149997] jit_ns=[0, 0, 0]`.
The interpreter executes the first iteration and one after each full
65,536-iteration native batch. The final array reports JIT compilation
time, excluding the separate AOT build and load.

## What the loader accepts

- Complete checked i32 loops, including forward control flow, and scalar
  Number loops with supported arithmetic, comparisons, Boolean values
  and bitwise operations. The existing register and region limits apply.
- Read-only numeric indexing of packed arrays and ordinary numeric typed
  arrays through 32-bit integers and Float32/64. Float64 storage is borrowed.
  The cold plan stages other numeric formats as doubles. Fused reads such as
  `rows[i].price` project numeric fields from dense arrays of records.
- Stable numeric data properties, ordinary prototype chains, and lengths
  of arrays, typed arrays and primitive strings. The runtime checks live
  descriptors without calling getters. A changed method or accessor can
  force interpreter replay.
- Recognized straight-line Math calls including abs, sign, clz32, sqrt, fround, min,
  max, imul, square, and floor/ceil/trunc on SSE4.1. Primitive strings
  support charAt, charCodeAt and the one-unit substring(i, i+1) pattern.
  Cold string views use UTF-16, widening Latin-1 on entry.
- Staged inputs are limited to 65,536 elements per view. Holes, unsupported
  values or excessive staging fall back at execution. A successful compile
  does not guarantee native entry for every input. Writes, arbitrary calls
  and callback compilation still need the VM. Unsupported sites return
  `AotError::Unsupported`.
- The caller must install before profiling begins at the selected site.
  The VM checks types and overflow on every batch. Failed guards discard
  uncommitted changes and return to the interpreter. A finite iteration
  limit disables native entry.

## Embedding and trust

`CodeBlock::compile_inferno_aot(RegionId(index))` returns an owned
`InfernoAot`. Call `image.install(block)` directly for in-process reuse,
or persist `image.as_bytes()` to transfer it to a second process.
The [example](../core/engine/examples/inferno_aot.rs) demonstrates both
the producing and consuming API calls.

**Treat the file as a native executable.** Only use `run-trusted` or
`unsafe InfernoAot::from_trusted_bytes` on unmodified output from the
same trusted engine build. Keep the producer, storage and transport
under your control. Never load files supplied by a web page or guest
JavaScript. The CRC32 checksum detects accidental corruption. It provides
no authentication or machine-code verification.

The file stores a versioned target tag, loop ID, text length, required CPU features, engine
version, frame kind, register count, loop bounds, batch limit,
complete bytecode, position-independent text and a trailing checksum.
Number plans also check property and binding names, string constants and
object literal layouts. The latter include field names as UTF-16 code
units and source register indices. The cached shape stays in the realm.
Regenerate older images for format version 8, which adds the fixed-key
object literal instruction and updates the compatibility record.
The producer records instructions actually selected, including any optimized
loop prefix. If the host lacks a required feature, installation returns
`UnsupportedCpu` before mapping code or changing the site's JIT state.
Set `WUSTITE_X64_BASELINE=1` before starting the producer to target the
SSE2 baseline. This also excludes loops requiring SSE4.1 rounding.
Installation reconstructs the plan from the target structure map, checks
the compatibility record and copies only the text into a fresh writable
mapping before changing it to executable. There are no embedded GC
addresses or serialized executable pointers. Plan reconstruction costs
time, but it runs no optimizer or machine-code emitter.

## Verification

```bash
cargo test --locked -p boa_engine --features inferno-aot --lib
taskset -c 2 python3 benches/compare_aot.py "$bin" > aot.csv
```

The cross-process test launches a new compiler for each image. After it
exits, the test runs the interpreter, automatic JIT and trusted loader in
separate processes, rotating their order.

### Guarded loop measurements

On the same 14 selected inputs, the compiler at `82a26d43` accepted four
scalar loops. The expanded compiler accepted all 14. This measures the
specific patterns in [the driver](../benches/compare_aot.py), not a share
of all JavaScript programs. [Seven rounds](measurements/jit-aot-guarded-cpu2.csv)
gave 98 matching results, each with 149,997 Inferno iterations, zero
runtime compilation and zero bailouts. Each image also failed installation
on a different function. The driver uses the ordinary adaptive JIT build
with `inferno-aot` and no backend pinning.

Medians in microseconds on a Core Ultra 9 185H, Linux x86-64, CPU 2,
Rust 1.100.1. The first column sums load and call per run before taking
the median. All columns exclude source evaluation, VM startup and the
separate offline compilation step. JIT call time includes compilation.

| Loop | Load + AOT call | AOT call | JIT call |
| --- | ---: | ---: | ---: |
| Packed array | 224.0 | 166.6 | 606.1 |
| Uint16Array | 279.9 | 213.4 | 670.5 |
| Record field | 233.6 | 172.7 | 620.3 |
| charCodeAt | 236.6 | 175.0 | 980.8 |
| Math.sqrt | 501.4 | 436.2 | 592.9 |
| Moving average | 503.9 | 421.5 | 484.9 |
| Bit mask | 1210.4 | 1148.1 | 1215.4 |

The moving average lost its advantage once loading was included. The bit
mask timings were close. CPU frequency was uncontrolled.

### Historical scalar measurements

The original four scalar cases ran nine times each. Those 36 comparisons
returned the same printed numbers. Every AOT run committed 149,997 iterations in
Inferno with no JIT compiles or bailouts. Loading each image against
a different function failed with `Mismatch`. Unit tests also check
bitwise results, malformed records, overflow, retry, iteration limits
and a function with an installed loop and an interpreted loop.

[Recorded samples](measurements/jit-linux-x86_64/aot.csv) were taken on
an Intel Core Ultra 9 185H with Rust 1.100.1. The table gives medians
over nine rounds in microseconds for one call of 150,000 iterations.
The JIT column includes ordinary warmup and runtime compilation. These
measurements used the original fixed policy at `b4c7f6be`, where the
inputs fit below the first promotion threshold. New builds use adaptive
promotion by default and can reach Inferno during the counter example.

| Loop | File bytes | Offline compile | Load | AOT call | Load + AOT call | JIT call |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Counter | 166 | 27.0 | 36.9 | 12.3 | 49.2 | 139.2 |
| Branch | 281 | 40.8 | 38.0 | 214.3 | 253.9 | 269.5 |
| Moving average | 444 | 65.7 | 59.9 | 488.2 | 547.4 | 509.8 |
| Bit mask | 394 | 72.8 | 81.2 | 1268.1 | 1349.3 | 1351.8 |

Load includes reading a recently written file, checking it, building
the target map and plan and installing executable memory. Offline compile
excludes the file write. The combined column takes the median of the sums
within each round. All timers exclude process startup, JavaScript parsing
and function creation. The counter benefits from Inferno's empty-loop
specialization. Loading cost outweighed the call savings for the moving
average. Some runs had large outliers and CPU frequency was uncontrolled.
The small difference on the bit mask is inconclusive.

## Reusing a profile across processes

Enable `jit-profile` for data-only JIT hints. The `inferno-aot` feature
includes it. Call `CodeBlock::export_jit_profile` after a representative
run. Save the bytes privately because they include the function bytecode
and cached property names. On a fresh block, select the promotion policy
first and call `import_jit_profile` before execution or AOT installation.

The format stores the engine version, register count, bytecode, property
names, loop boundaries, three native iteration counts, bailouts and side
exits per loop. The loader checks framing, CRC and block compatibility
before applying any hints. A loop with at least 4,096 committed iterations
and no bailouts or side exits becomes eligible on its first backedge.
The threshold is experimental. The loader returns these candidates in
descending order of work. Fresh type guards, call checks, execution limits
and promotion measurements still apply. A profile carries no native
instructions or VM pointers. Source text and the entire constant pool
are outside its matching rules. Cache profiles by application and function
as well as engine version to avoid misleading scheduling hints.

The following commands use the same executable in separate processes.

```bash
dir=$(mktemp -d)
tool=target/release/examples/inferno_aot
echo '(function(n){let x=0;while(x<n)x++;return x;})' > "$dir/count.js"
"$tool" profile "$dir/count.js" "$dir/count.prof" 1000000
"$tool" jit-profiled "$dir/count.js" "$dir/count.prof" 1000000
"$tool" compile-hot "$dir/count.js" "$dir/count.prof" "$dir/count.aot"
"$tool" run-trusted "$dir/count.js" "$dir/count.aot" 1000000
```

`compile-hot` skips unsupported candidates and emits one eligible
loop. The normal native-image trust requirements apply to `run-trusted`.
An embedder may install multiple selected images after importing hints.
Remaining sites in the block interpret even when marked hot.
