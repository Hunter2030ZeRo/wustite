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

Only synchronous dispatch checks the recorded backedge. After 32 interpreted
backedges the next eligible hit consults the map. A straight loop goes
directly to region compilation. For a loop with an internal comparison the
interpreter records one actual iteration as pairs of bytecode offsets. The
recorder follows the same frame and code block up to the original backedge.
A call, opaque opcode, other backedge or unexpected transfer cancels the
recording. A fresh attempt requires another warmup.

The planner reads instruction facts without decoding bytecode again. It
accepts up to 64 operations plus one iteration counter and the backedge,
with at most 32 distinct VM registers. A single signed comparison must
exit to the loop fallthrough before the counter. Supported operations are
integer constants, moves, increment, decrement, addition, subtraction,
forward jumps and fused comparisons (`<`, `<=`, `>`, `>=`). Every referenced
slot, including temporaries, must contain an exact i32 on entry. This
conservative rule excludes negative zero.

## Trace and region selection

The trace follows the observed arm of each internal comparison and guards
the other arm. A guard miss commits all slots and resumes interpretation
at the alternate PC. The iteration counter includes the partial body.
This preserves effects before the guard and lets an uncompiled cold arm
perform a property access, call a function or throw exactly once.

A guard miss after fewer than 128 completed iterations adds one point to
a saturating counter. Longer runs and normal returns subtract one. At four
points the next eligible backedge tries to compile the entire loop from
the structure map, including both arms and their joins. This attempt runs
once per site. Success replaces the trace with tier 1 region code and
restarts promotion accounting. Failure keeps the trace. Continued frequent
misses trigger another warmup at eight points. These heuristics limit
recompilation and can miss later changes in branch behavior.

## Adaptive register allocation

SnakeDance uses EDX, ESI and R8D through R11D. RDI points to a private
scratch frame, ECX counts iterations and EAX handles temporary results.
Plans using up to six VM slots retain a direct assignment in first-use
order. Larger plans start with linear scan. Two reverse passes compute
liveness over forward branches and one backedge. Each slot gets a single
interval from first to last occupancy. When all registers are busy, the
interval ending farthest away spills to scratch.

A new allocation is considered at the next eligible entry after at least
16,384 committed tier 1 iterations, once estimated scratch traffic reaches
65,536 accesses and the guard miss counter is zero. Traffic is the static
loop-body access count times committed iterations. The estimate counts
both arms of a region and excludes entry and exit transfers. It does not
measure cache misses or actual dynamic traffic.

The second pass builds an interference graph from per-instruction
occupancy, so two slots can share a register even when their enclosing
intervals overlap. Greedy coloring prioritizes slots with many references
and breaks ties by degree. It charges the extra writes needed when a
register gains a second owner. A candidate with equal or greater estimated
traffic is discarded before emission. There is at most one attempt per
plan. Changing from trace to region starts a new plan. Recoloring keeps
the existing promotion count, and a due Cranelift promotion takes priority.

Spills and slots sharing a register write through to their private homes.
The entry loads shared slots only when live at the header. Exclusive
registers load on entry and flush on every successful exit. Thus a side
exit sees all slots, including values dead to the remaining native path.
An overflow discards the entire private frame. The VM is unchanged until
a successful return.

SnakeDance emits directly from the plan, patches relative branches
and changes the anonymous mapping from writable to executable. It builds no
SSA graph. Cranelift uses frontend variables and checked arithmetic. LLVM
optimizes a generated module with signed overflow intrinsics. Each new tier
consumes the same plan. No tier disassembles or recompiles a previous tier's
machine code.

## Execution and fallback

The only native argument is a pointer to 32 private i32 slots. Native code
cannot call JavaScript, allocate GC objects or hold VM pointers. The returned
integer controls writeback.

| Return value | VM action |
| --- | --- |
| -1 | Discard the batch, disable this site, resume at the entry |
| 0 through 65535 | Commit values and iteration count, jump to fallthrough |
| 65536 | Commit values and iteration count, resume at the entry |

For a guard miss the low 17 bits encode completed iterations and the
upper bits encode one plus the index in the plan's side exit table.

A zero-body exit can still commit the for-loop update. Batch boundaries
also permit a new tier to take over during a single long invocation.
A type mismatch retries after warmup. An invalid initial plan disables the site.
Finite loop budgets, active opcode logging, fuzz builds and asynchronous budgeted
dispatch stay interpreted.

Promotion is synchronous. After 262144 committed SnakeDance iterations,
the next eligible entry requests Cranelift. After 8388608 committed
Cranelift iterations, it can request LLVM. A failed promotion keeps the
existing code. These thresholds are experimental. Small loops can already
run as fast in tier 1 as in a higher tier. The current implementation has
no background compilation, global code-cache budget, object fast paths,
floating-point lowering or general deoptimization support.

## Reproduction

Run from the repository root. The summation example reports cold and warm
times. The trace_region example exercises a rare alternative, alternating
branches and register pressure. It checks each against an interpreter run, then
checks 600 calls per function. Both examples report the median and p95 of
the last 100 calls. LoopStats reports native work, guard exits and tier 1
trace and region counts. The compile_ns counters include executable memory
setup, successful tier 1 plan construction and all coloring attempts.
They exclude recording and static map construction.

On supported native builds the pressure case also reports median timings
over 101 fresh functions. It times identical 12,000-iteration calls before
and after coloring. Untimed calls trigger compilation. The separate
color_ns metric includes graph construction and any re-emission, and is
already included in compile_ns[0]. Compare multiple processes on the same
CPU. These small integer loops do not measure general JS speed.

```sh
cargo test --locked -p boa_engine --lib --features snakedance vm::jit
cargo test --locked -p boa_engine --lib --features jit-llvm
export CARGO_PROFILE_RELEASE_LTO=false
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
for features in structure-map snakedance jit jit-llvm
do
    cargo run --locked --release -p boa_engine --features "$features" --example snakedance
    cargo run --locked --release -p boa_engine --features "$features" --example trace_region
done
```
