# SnakeDance and tiered loop compilation

This experimental path targets Linux x86-64 with the SysV ABI. Other targets
keep the interpreter. All tiers are opt-in. The default build keeps the
original bytecode format and does not store loop metadata.

| Cargo feature on boa_engine | Highest available tier |
| --- | --- |
| structure-map | Interpreter with static analysis and inspection APIs |
| snakedance | Direct x86-64 emission |
| jit or jit-cranelift | Cranelift |
| jit-llvm | LLVM O2 and MCJIT via the system libLLVM.so |

LLVM requires a linkable shared library with the LLVM C API. The prototype
was exercised with LLVM 23.1.7. The SnakeDance-only build requires neither
LLVM nor Cranelift.

## From the bytecode compiler to native code

The bytecode compiler records (entry, backward jump, fallthrough) when it
emits a loop's final jump. A for loop can enter at the update expression.
Using the condition as the entry would silently skip the update. After
jump patching, the [structure map](structure_map.md) captures block edges,
regions, instruction facts, operation sites and local value definitions.

Only synchronous dispatch checks the recorded backedge. A static barrier
rules out unsupported loops before profile allocation. After 32 interpreted
backedges the next eligible hit lowers the map interval into a small plan.
No bytecode decoding occurs in this step. The planner accepts up to 64
operations and six distinct VM registers. It checks
for a single signed less-than exit to the fallthrough and a single iteration
counter increment. Integer constants, moves, increment, decrement, addition
and subtraction are supported. Anything else stays in the interpreter.
All referenced slots, including temporaries, must be exact i32 numbers on
entry. This deliberately conservative rule excludes negative zero.

SnakeDance assigns the slots to EDX, ESI and R8D through R11D in order of
first occurrence. It emits directly from the plan, patches relative branches
and changes the anonymous mapping from writable to executable. It builds no
SSA graph. Cranelift uses frontend variables and checked arithmetic. LLVM
optimizes a generated module with signed overflow intrinsics. Each new tier
consumes the same plan. No tier disassembles or recompiles a previous tier's
machine code.

## Execution and fallback

The only native argument is a pointer to six private i32 slots. Native code
cannot call JavaScript, allocate GC objects or hold VM pointers. The returned
integer controls writeback.

| Return value | VM action |
| --- | --- |
| -1 | Discard the batch, disable this site, resume at the entry |
| 0 through 65535 | Commit values and iteration count, jump to fallthrough |
| 65536 | Commit values and iteration count, resume at the entry |

A zero-body exit can still commit the for-loop update. Batch boundaries
also permit a new tier to take over during a single long invocation.
A type mismatch retries after warmup. An unsupported region stays disabled.
Finite loop budgets, active tracing, fuzz builds and asynchronous budgeted
dispatch stay interpreted.

Promotion is synchronous. After 262144 committed SnakeDance iterations,
the next eligible entry requests Cranelift. After 8388608 committed
Cranelift iterations, it can request LLVM. A failed promotion keeps the
existing code. These thresholds are experimental. Small loops can already
run as fast in tier 1 as in a higher tier. The current implementation has
no background compilation, global code-cache budget, object fast paths,
floating-point lowering or general deoptimization support.

## Reproduction

Run from the repository root. Each benchmark evaluates a function once,
then calls it 600 times with n = 20000 and checks every result. It prints
the first call, the median and p95 of the final 100 calls and, for native
builds, cumulative per-tier work and compilation time. Compile time includes
executable memory setup and tier 1 plan construction. Compare multiple processes on
the same CPU. The benchmark only measures one integer summation loop.

```sh
cargo test --locked -p boa_engine --lib --features snakedance vm::jit
cargo test --locked -p boa_engine --lib --features jit-llvm
export CARGO_PROFILE_RELEASE_LTO=false
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
for features in structure-map snakedance jit jit-llvm
do
    cargo run --locked --release -p boa_engine --features "$features" --example snakedance
done
```
