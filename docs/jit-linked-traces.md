# Linking numeric traces on Linux x86-64

For subsequent changes to property guards, nested calls and branch recording,
see [sharing guards across numeric paths](jit-trace-guards.md). The scope
and measurements below refer to the earlier implementation.

This extends the [initial path compiler](jit-paths.md). All three JIT tiers
use the same structure maps. Inferno-only AOT and asynchronous dispatch
continue to bypass this recorder.

## Compilation boundaries

- **Continuation linking.** The synchronous recorder follows up to 80
  bytecodes on the executed path. The first image ends within 20 bytecodes
  or earlier under register pressure. After 32 successful entries the
  compiler attempts to append the recorded suffix to the existing SSA plan.
  The installation visit resumes from the original PC. Later entries can
  execute the joined path in one image. An extra branch guard in the suffix
  or an allocation failure leaves the short image in place.
- **Register forwarding.** A use of a VM register after the join reads its
  latest SSA definition. The allocator reuses XMM registers at last use
  and keeps guard operands and final writes live through publication.
  Inputs and outputs each fit in 14 private numeric slots. Each tier keeps
  its own expression sharing policy. No native image retains a GC pointer.
- **Calls.** A hot ordinary call followed by a register pop can inline
  a numeric return path and up to 12 caller bytecodes. The compiler
  recognizes a single relational split with up to two return arms.
  It restricts candidates to eight supplied arguments, 24 registers
  and 32 decoded callee instructions. It checks code identity, runtime
  limits and numeric inputs on entry, reloading captured bindings from
  the actual closure. Unsupported targets, getters, nested calls and
  exceptions remain the VM's responsibility. A failed guard leaves the
  call stack intact. The optimization does not speculate through arbitrary
  JavaScript effects.
- **Fields.** Named reads reuse the bytecode PIC. The runtime checks the
  ordinary receiver, shared shape, cached data descriptor and, where
  applicable, the prototype. It loads the current numeric slot into
  private input storage. The native image consumes this input together
  with the other arithmetic operands. No object address or property value
  is baked into machine code. A miss, accessor, proxy or nonnumeric value
  returns to ordinary dispatch. Computed keys and stores still end these
  path transactions. Existing loop backends can handle additional cases.

The example reports `linked` for committed transactions crossing a numeric
boundary or continuing into caller arithmetic, `trace_calls` for calls
completed without a callee frame, and `trace_fields` for committed named
reads. These counters overlap. A property guard miss contributes to
`type_exits`. All counters describe the inspected code block only.

## Controlled comparison

The [driver](../benches/compare_paths.py) ran ten functions, eight
configurations and 16 rotations on logical CPU 2 of an Intel Core Ultra
9 185H. Each [raw sample](measurements/jit-linked-cpu2.csv) measures a
fresh process's first call over 100,000 iterations, including JIT work.
Source loading and process startup are excluded. Node.js 26.15.1 supplied
reference outputs. All 1,280 results matched. Missing counter fields are
blank. The last three columns in the CSV count successful native path
transactions for the inspected code block.

The first five timing columns are successive adaptive builds. Before
already includes composed Number lowering and the original path compiler.
Links adds register forwarding, Calls adds guarded inlining, PIC adds field
reads, and Final adds table-based dispatch and scratch array reuse. The
last three columns pin the final implementation to the indicated backend.
All times are medians in milliseconds.

| Workload | Before | Links | Calls | PIC | Final | SnakeDance | Graviton | Inferno |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| call-store | 0.478 | 0.458 | 0.449 | 0.453 | 0.458 | 0.446 | 0.287 | 0.300 |
| call-local | 0.308 | 0.302 | 0.286 | 0.299 | 0.304 | 0.288 | 0.265 | 0.273 |
| inline-store | 0.374 | 0.369 | 0.368 | 0.370 | 0.375 | 0.359 | 0.257 | 0.274 |
| inline-local | 0.277 | 0.293 | 0.268 | 0.275 | 0.271 | 0.268 | 0.252 | 0.261 |
| dense | 40.309 | 28.437 | 30.171 | 29.959 | 28.718 | 28.246 | 28.292 | 28.265 |
| repeated | 27.035 | 27.078 | 28.253 | 28.367 | 27.594 | 27.093 | 27.029 | 27.094 |
| short | 30.965 | 28.282 | 29.527 | 29.330 | 28.897 | 28.132 | 28.003 | 28.108 |
| branch | 21.158 | 21.436 | 22.094 | 22.469 | 21.813 | 22.028 | 22.047 | 21.953 |
| callee | 34.528 | 34.191 | 17.621 | 17.141 | 16.592 | 16.364 | 16.688 | 16.299 |
| fields | 30.204 | 30.035 | 31.878 | 22.847 | 21.337 | 21.092 | 21.123 | 21.103 |

- The dense loop completed 99,956 linked transactions. The short arithmetic
  loop completed 99,952. Both gains first appear with continuation linking.
- The called function has two numeric return arms. Its caller inlined 99,969
  calls with no call guard exits, including the caller's addition in the
  same image. The field case handled 199,964 reads from two layouts.
- The final dispatch change reduced the PIC build's median in each of
  the six path workloads. Repeated products and the branch case still took
  2.1% and 3.1% longer than Before. The inline-store control changed by
  +0.2%. These timings alone do not distinguish code layout, dispatch
  overhead and other sources of variation.
- The geometric mean of Before divided by Final was 1.27 across the six
  path workloads and 1.16 including the four controls. These ratios describe
  this local suite only. The pinned timings give no consistent winner across
  the six path cases.

### Reproduction

Build each example sequentially with rustc 1.100.1. Copy the executable
after each build so that Cargo's shared example path cannot overwrite a
comparison input. The driver checks the binaries for duplicate contents.

| File | Revision | Features |
| --- | --- | --- |
| before | df429469 | inferno-aot |
| linked | dfa5b751 | inferno-aot |
| calls | 3933c166 | inferno-aot |
| fields | 3aa4f6a4 | inferno-aot |
| adaptive | 4ea4e36e | inferno-aot |
| pinned | 4ea4e36e | inferno-aot,jit-number-bench |

```sh
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
cargo build --locked --release -p boa_engine --example inferno_aot --features inferno-aot
# Save target/release/examples/inferno_aot under the file name above.
# Add jit-number-bench to the features for pinned.
taskset -c 2 python3 benches/compare_paths.py before linked adaptive pinned \
    --calls calls --fields fields --rounds 16 > samples.csv
```
