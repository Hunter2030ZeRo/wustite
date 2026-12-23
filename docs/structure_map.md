# Wustite structure map

The map belongs to one Boa CodeBlock. The interpreter, SnakeDance and the
optimizing tiers can use its IDs without compiling or running a function.
The standalone feature does not require a native backend.

```sh
cargo run --locked -p boa_engine --features structure-map --example structure_map
cargo test --locked -p boa_engine --features structure-map --lib vm::jit::structure_map
```

## Full map construction

The standalone structure-map feature performs these steps eagerly.
On native SnakeDance builds, only step 1 runs unconditionally. The public
structure_map() inspection method can materialize the full tables once.
Reading loop_offsets() and jit_loop_stats() does not trigger inspection.

1. The byte compiler records loop offsets in emission order. The backedge
   offset identifies the loop even when several regions start at the same PC.
2. At ByteCompiler::finish, all branch targets have been patched. One
   sequential decode records transfers, semantic operations and definitions.
   The decoder uses Boa's own InstructionIterator. Variable-size operands
   never become separate entries.
3. The builder sorts block boundaries, creates forward and reverse edge
   tables and splits blocks at exception boundaries. Conditional edges
   distinguish taken and fallthrough without assigning a truth value.
   Each protected block gets a conservative exceptional edge to its
   innermost handler. A suspension gets a resume edge. Returns and uncaught
   throws have no in-function target.
4. A forward pass links known inputs to local definitions. A prefix sum
   produces region counts without walking each nested loop body again.
5. The builder consumes the temporary vectors. CodeBlock holds an Rc of
   the resulting boxed slices. Debug builds verify the result. Cloning a
   CodeBlock shares the map and starts a fresh native profile.

## Reading the tables

All ranges are half-open. PC means byte offset, while an ID indexes a table.
The same bytecode can produce a different map after a compiler change.
Do not persist IDs across recompilation.

| Query                               | Meaning                                                                          |
| ----------------------------------- | -------------------------------------------------------------------------------- |
| instruction_fact(pc)                | Exact opcode boundary, with no entry for an operand byte                         |
| block_by_pc(pc)                     | Block containing this byte                                                       |
| successors / predecessors           | Directed edges, retaining parallel table entries                                 |
| regions_by_entry_pc(pc)             | Every loop or conditional block beginning here                                   |
| loop_by_tail(pc)                    | Binary search on the ordered backedges used by dispatch                          |
| region_blocks / region_instructions | Borrowed slices with no copying                                                  |
| exits(id)                           | Edges reaching an in-function block outside the selected region                  |
| operation_site / value              | Static operands and register definitions                                         |
| unary_call(id)                      | Callee push, argument and result of a single balanced call in a loop             |
| leaf_expression()                   | Straight-line expression and source of the first ordinary return                 |
| storage_bytes()                     | Map header and retained table contents, excluding allocator and runtime overhead |

A branch region is the decision block. Its arms can contain loops or other
branches. A loop region spans the emitted byte range through the closing
jump. It does not claim dominance or single-entry properties. For example,
the initial jump of a for loop can skip the update on its first iteration.

## Evidence and execution

A definition is a write at one PC. A register may have many definitions.
Both full and locally decoded maps attach an optional inclusive signed
range to each `ValueFact`. A range means `Fact::Proven(SlotType::Int32)`
on normal completion. Exact integer literals, including exactly representable
double constants, have equal endpoints. A copy inherits the reaching
definition's evidence. Overflow, possible negative zero, fractional results
and unsigned values above i32::MAX cannot establish this proof.

The resolver propagates bounded addition, subtraction, multiplication,
increment, decrement, unary signs and nonnegative remainder. It can prove
`x & 7` lies in [0, 7] even with an unknown argument because a mixed
BigInt/Number operation would throw. Two unknown bitwise operands might
both be BigInts. Their result stays unproven. The compiler still checks
the inputs before eliding JavaScript coercion. A proven result alone
does not authorize removing side effects or exceptions.

Arguments and loop-carried inputs start unknown. At a backedge the
[Number compiler](jit-codegen.md) can prove an invariant using checked
entry values and a closed recurrence. This proof belongs to the reusable
loop plan. It never upgrades an observation to a static fact.
Named properties, length, indexed reads
and binding loads retain operands but have unknown results. A possible
getter or dynamic lookup invalidates earlier local evidence. Opaque
instructions, calls and new blocks also stop local propagation.

The map retains explicit call counts and conservative i32 barriers.
SnakeDance can also validate a read-only Number region across selected
barriers using runtime guards on the complete plan. A zero
barrier count alone never authorizes execution. Plan::read still checks
the exact sequence, exit targets and register bounds. The runtime still
validates the current JS values. A [trace](snakedance.md) can skip a cold
arm containing property access. The interpreter executes that arm on a
guard miss. Whole-loop compilation checks both arms and permits internal
forward jumps to verified instruction boundaries. Recording and guard
counters belong to the runtime and never change a static fact.

## Calling convention and leaf expressions

Push, pop, one-argument call, return accumulator, return check and return
occupy existing instruction records. Global-object lookups retain the binding
index. Remainder is a binary operation with a guarded Number candidate.
The verifier checks stack operand registers. Integer recording still stops
at stack operations and calls. All of these effects remain barriers to
ordinary local propagation.

The Number planner queries the caller and callee maps only for candidate
calls. The caller query pairs three ordered pushes (receiver, function and
argument) with one call and an immediate result pop. It rejects control
transfers inside the body. The callee query accepts a restricted expression
over argument zero, constants, moves, named reads and arithmetic followed
by a balanced return. Both queries use borrowed facts. In lazy mode a candidate
callee is decoded once per inlining attempt with a 32-instruction bound. The compiler separately checks the code kind,
limits, argument representation and field descriptors. A runtime guard
keeps an Rc to the immutable callee map and rechecks its identity before
every batch. No GC-managed function or object is retained by the plan.

## Cost and scope

With native compilation enabled, each code block starts with three u32
offsets per loop. One bounded decode supplies local operations, operands,
definition links and counts when a loop is selected. Loops with internal
branches can retain these facts for recording, trace selection and region
widening. Straight loops discard the decoder after lowering. Native plans,
temporary scratch and profiles are separate from the static tables.
The standalone interpreter build without structure-map keeps no metadata.

### Admission

The default native policy samples four iterations between backedges one
and five. A unit increment or decrement followed by an optional integer
literal and an ordered comparison to the loop exit provides a trip-count
estimate. The VM frame counter must advance by four. This check filters
some interrupted samples but cannot prove frame continuity. The bound or
counter may change. These estimates never authorize an unchecked operation.

For byte span B capped at 1024, the initial compilation estimate is
12000 + 65 B ns. The saving estimate per iteration is 75% of the observed
time capped before discount at 600 + 12 B ns. These experimental constants
are machine dependent. If projected savings exceed the estimate, request
compilation at backedge five. Otherwise, when fewer than 64 iterations
remain, defer to at least the first hit beyond the predicted end. Unknown
and longer unprofitable projections keep the cumulative fallback at hit 33.
Retries after guard failures retain the existing backoff. The profile
reports the forecast and first request separately from successful compilation.

### Tier handoff

The i32 plan freezes its forward join bitmap and modified-slot mask at
validation. SnakeDance uses these for coloring decisions and frame commits.
Graviton and Inferno reuse the validated plan. After rewriting integer
operations they recompute these masks and validate the new branch targets.
Widening creates a new plan from the cached region. The Number plan freezes
tag tests and tag writes after inlining. All tiers consume the same checks
with the same guarded frame layout. No tier keeps borrowed JS addresses.
Promotions do not decode bytecode or repeat inlining. Layout facts are
shared at the plan level. All three tiers share the x86-64 encoder.
LoopStats counts local loop decodes, cached input reuses and successful
tier handoffs separately. A failed promotion retains the current executable.

This first version limits value propagation to one block. It does not yet
implement inter-block fixed-point analysis, escape analysis, alias analysis
of objects, precise side effects, complete live-in sets or deoptimization
snapshots. Unsupported opcodes stay opaque. Static information cannot be
used to elide runtime guards without a new proof.

## Controlled SnakeDance ablation

One Linux x86-64 release executable supports four modes with jit-map-bench.

| WUSTITE_MAP | Analysis                                    | Admission                   |
| ----------- | ------------------------------------------- | --------------------------- |
| direct      | Temporary local decoding on each request    | Hit 33                      |
| eager       | Full inspection map during byte compilation | Hit 33                      |
| selective   | Lazy region facts with branch reuse         | Hit 33                      |
| adaptive    | Same selective analysis                     | Cost forecast with fallback |

All four share the new lowered plans. Comparing selective with adaptive
isolates admission. Comparing eager with adaptive combines construction
and admission. This experiment runs only SnakeDance. To exercise both
promotions, run the separate jit-inferno tests below.

Run from the repository root on a free CPU. Substitute an available CPU
number for 2 where necessary.

```sh
export CARGO_PROFILE_RELEASE_LTO=false
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
cargo build --locked --release -p boa_engine --features jit-map-bench --example js_workloads
taskset -c 2 python3 benches/compare_maps.py target/release/examples/js_workloads 20 > map-raw.csv
python3 benches/summarize_maps.py map-raw.csv > map-summary.csv
for mode in direct eager selective adaptive
do
    WUSTITE_MAP=$mode cargo test --locked -p boa_engine --lib --features jit-map-bench
done
cargo test --locked -p boa_engine --lib --features jit-inferno vm::jit
```

Each round balances four process positions across a four-round cycle. There are seven fresh contexts per
case and mode after a discarded reference context. Argument preparation
is separate. The total timer starts before Script::parse and ends on return
from the first call. It includes the bytecode compiler, map construction,
top-level script evaluation, and first call. First-call JIT time combines
input preparation and successful compilation counters. It excludes trace
recording, scratch destruction and native execution. The warm median uses
the first measured context with three additional warmups. A short loop
can cross the compilation threshold during warmup. All modes must match the interpreter result bits.
The three fixed-policy modes additionally match cold and warm fingerprints,
iteration counts, side exits, bailouts and inlining. Adaptive admission can
change the installed code and execution counts. The last seven raw columns
report the first loop's admission, total local decode, reuse and early
admission counts, then the first loop's forecast. Zero denotes a missing
forecast when the estimate is zero.

Table bytes cover the script and declared code blocks reachable through
its function constants. They omit prebuilt arguments, allocator overhead,
common CodeBlock fields, runtime profiles, temporary vectors and executable
memory. The byte counter includes offset payloads, retained local decoder capacities
and full map tables where present. It excludes shared plan data. These figures are not process RSS.

Summary rows use per-process medians and equally weighted geometric means
over the original 13 cases. The JIT aggregate uses the 12 native cases.
Byte counts are summed. The paired change is 100 times (candidate/baseline - 1)
with a median over pairs and a percentile 95% interval from 5,000 bootstrap
resamples of whole pairs. Negative time changes favor the candidate. Intervals
measure run-to-run variability on this machine. The ten additional cases
are separate diagnostics. Individual case intervals are exploratory.

### Initial measurements

Linux x86-64, Core Ultra 9 185H, CPU 2, rustc 1.100.1, 20 rounds.
The 13-case paired median startup change (parse through first return)
was −3.31% versus eager (95% interval −4.74% to −2.46%), −1.35%
versus selective (−2.92% to −0.23%), and −1.34% versus direct
(−2.56% to +0.53%). Adaptive retained 1,484 table bytes across the
suite versus 33,272 eager and 240 direct. In the 12 native cases the
adaptive first JIT preparation and compile time increased 21.19% versus
eager. Warm time changed −0.09% versus eager and +0.35% versus selective.

The chain32 diagnostic reads four inherited fields through twelve
prototype levels. Adaptive admitted on hit five in 140/140 cold samples.
Against selective its first call took 40.17 versus 71.07 microseconds,
including compilation. Sum32 made no cold native entry in either mode.
Its first call cost increased 9.44% with probing. First_hot, a 64-trip
sum, avoided the fixed policy's late compilation in all 140 samples.
In widen, selective reused one decode twice. Its JIT preparation and
compilation cost fell 7.47% versus direct. These case-specific observations
are sensitive to the machine and the test inputs.

The 9-million-iteration tests cover both promotions and guard failures
separately. No upper-tier speedup can be inferred from these timings.
