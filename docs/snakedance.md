# SnakeDance and tiered loop compilation

See [synchronous path tracing](jit-paths.md) for numeric code outside recognized loops, branch guards and measurements.

This experimental path targets Linux x86-64 with the SysV ABI. Other targets
keep the interpreter. All tiers are opt-in. The default build keeps the
original bytecode format and does not store loop metadata.

| Cargo feature on boa_engine | Highest available tier                               |
| --------------------------- | ---------------------------------------------------- |
| structure-map               | Interpreter with static analysis and inspection APIs |
| snakedance                  | Direct x86-64 emission                               |
| jit-graviton                | Graviton, local optimization and direct emission     |
| jit or jit-inferno          | Inferno, loop specialization and value numbering     |

The old Cargo feature names `jit-cranelift` and `jit-llvm` select Graviton
and Inferno respectively. All three tiers use the built-in encoder.
No system compiler library is needed.
See the [tier measurements](jit-measurements.md) for compile costs,
automatic promotion, coverage checks and reproduction commands.
The [JavaScript workload comparison](jit-surface.md) covers strings, dynamic
keys, closures, dense array builtins and the cost of short batches.
See the [code generation comparison](jit-codegen.md) for emitter time,
image sizes and the latest array callback measurements.

## From the bytecode compiler to native code

The bytecode compiler records (entry, backward jump, fallthrough) when it
emits a loop's final jump. A for loop can enter at the update expression.
Using the condition as the entry would silently skip the update. The native build initially keeps just these three offsets. It builds
[structure map](structure_map.md) facts for a selected region on demand.

Only synchronous dispatch checks the recorded backedge. A unit-step loop with an
integer bound can enter on the fifth backedge if measured interpreter
cost and projected remaining work justify compilation. The fallback
uses 32 interpreted backedges and admits on the next hit. A straight loop goes
directly to region compilation. For an integer loop with an internal comparison the
interpreter records one actual iteration as pairs of bytecode offsets. The
recorder follows the same frame and code block up to the original backedge.
A call, opaque opcode, other backedge or unexpected transfer cancels the
recording. A fresh attempt requires another warmup.

The i32 planner reads instruction facts without decoding bytecode again. It
accepts up to 64 operations plus one iteration counter and the backedge,
with at most 32 distinct VM registers. A single signed comparison must
exit to the loop fallthrough before the counter. Supported operations are
integer constants, moves, increment, decrement, addition, subtraction,
forward jumps and fused comparisons (`<`, `<=`, `>`, `>=`). Every referenced
slot, including temporaries, must contain an exact i32 on entry. This
conservative rule excludes negative zero.

## Counted loops with JavaScript effects

When the Number and i32 paths cannot compile an effectful loop, the JIT
can try the same structure map with live VM registers. This path recognizes
an increment or decrement followed by a fused comparison against another
register, a loop counter, a body with forward branches and a single
backedge. The counter and bound must be exact signed 32-bit integers.
Nested backedges, suspension and unknown opaque operations prevent admission.
This path is JIT-only. Inferno AOT-only mode skips even cached mixed plans.

Native code drives the index, loop test, branch destinations and polling.
SnakeDance checks overflow on each step. Graviton limits the batch to the
available counter range. Inferno also limits it to the remaining trip count.
Each basic block can precompute up to four expressions with the index on
the left and the index, bound or a known i32 on the right. The emitters
support `+`, `-`, `*`, `/`, `&`, `|`, `^`, `<<`, `>>` and `>>>`.
SnakeDance emits each expression independently. Graviton reuses converted
operands and Inferno also shares identical results. Each use checks the
actual operands before publishing the result, since earlier JS can mutate
either operand. A mismatch executes the original operation.

A helper runs each block's observable operations in order. Computed reads
can use dense array elements and ordinary own data properties. Computed
writes can update existing writable own data slots on ordinary objects.
Key coercion, proxies, accessors, inherited properties and misses use VM
semantics. Object, array and RegExp literals, concatenation, calls and
construction can stay in the plan through bytecode handlers. A frame
change, throw or unexpected control transfer returns control to the VM at
the live PC. An earlier call or write must never be replayed.

`LoopStats.mixed_iterations` counts completed iterations also included in
the per-tier counts. It does not measure the fraction of instructions
executed in machine code. `mixed_expressions` counts static emitted sites
and `mixed_compilations` counts installed plans. The `inferno_aot` example
prints the mixed counters after the tier counts in JIT mode.
See the [mixed loop measurements](jit-mixed.md) for checks and timings.

### Property access and calls in mixed blocks

Each native batch keeps a four-entry cache of immutable shared shapes,
string keys and own data slots. The cache holds its shapes and keys alive
while VM operations run. An identity miss still resolves the key by value.
Unique shapes, inherited properties, key coercion and accessors cannot
supply cached slots. Each store checks writability. An addition can use
the two current Number operands directly. Other operands keep JavaScript
coercion and concatenation order.

The call guard uses the actual function object on the operand stack and
the current realm's original intrinsic. Reassigned names and shadowed
methods keep their ordinary behavior. These specializations run as Rust
helpers called by the mixed loop.

- A single string argument to `JSON.parse` can be deserialized directly
  into engine arrays and objects in input order. Fractions, wide numbers,
  unpaired surrogate escapes, syntax errors and revivers use the full parser.
- Single-argument `JSON.stringify` can serialize primitive data, ordinary
  records with named fields and dense arrays into one UTF-16 buffer.
  A possible `toJSON`, getter, proxy, cycle, sparse array, replacer or
  spacing argument uses the original operation. Speculation never calls JS.
- Primitive strings support `charAt`, `charCodeAt`, `slice`, `substring`,
  `concat`, `indexOf`, `includes`, `startsWith` and `endsWith`. Index guards
  accept signed 32-bit integers. Offsets and lengths are UTF-16 code units.
- Stateless regular expressions with numeric `lastIndex` can run `exec`
  through the builtin matcher and capture builder. With an unmodified
  prototype `exec`, `test` can skip building the match array. Global and
  sticky expressions use normal dispatch for their state changes.

### Inline numeric functions in mixed blocks

The first ordinary call runs in the VM. If its structure map describes
a straight-line numeric return expression, the runtime can rebuild the
caller after the current native frame has returned. On subsequent calls
it verifies code identity, runtime limits and numeric inputs, including
the actual closure's current bindings. Arguments have already run once.
The block emits scalar instructions in place for the callee and resumes
after that call with the result. An unsupported or changed callee uses
normal call dispatch. Reentrant use of the same loop stays in the VM.

A plan can inline four sites with zero to three arguments each. Each leaf
has at most eight inputs and fourteen numeric definitions, including
constants and `+`, `-`, `*` and `/` expressions. Graviton shares repeated
loads and constants, and Inferno also reuses identical arithmetic.
`inlined_calls` counts installed sites. `mixed_inline_hits` counts completed
inline calls. The other dynamic counters are `mixed_slot_hits`,
`mixed_json_parses`, `mixed_json_strings`, `mixed_string_calls` and
`mixed_regexp_calls`.

## JavaScript Number regions

When the structure map contains operations beyond the i32 subset,
SnakeDance first tries a transactional Number region. This path is opt-in
through the existing snakedance feature. It emits scalar SSE2 instructions
on Linux x86-64 and uses XMM0 through XMM13 for VM values. XMM14 holds
one and XMM15 is scratch. Each region can reference up to four indexed
views and eight invariant property loads. The loop must fit the same
bytecode budget as the integer path. Repeated numeric reads from the same
register and layout can share a view. Record projections retain separate
views. See the [simple-statistics workload](jit-library.md) for examples.

- Number constants retain their IEEE bits. Addition, subtraction, increment,
  decrement, multiplication and division require numeric inputs. Relational
  branches check ordered comparisons, including the unordered NaN case.
  Unsupported conversions, string addition and BigInt stay interpreted.
- Numeric comparisons can produce JavaScript Boolean results for
  `==`, `!=`, `===`, `!==`, `<`, `<=`, `>` and `>=`. Both numeric equality
  forms reject NaN and treat signed zeros as equal. Conditions and
  logical operators (`!`, `!!`, `&&`, `||`) accept Numbers and Booleans.
  Short-circuit branches preserve the selected operand. NaN and
  both zeros are falsy. A separate frame
  tag preserves Boolean results on moves, branches, polls and return
  to the interpreter. A mixed comparison that needs coercion replays.
- A guarded `typeof` can produce the string `"number"`. A dedicated tag
  represents that string and guards both operands of equality tests.
  A nonnumeric input exits the batch. A conditional arm ending with an
  early return and a jump to the join point can also exit on entry.
  The VM resumes at the iteration header and evaluates the return expression.
- Unary plus and minus, bitwise complement, AND, OR, XOR, signed and
  unsigned shifts and the bytecode's `ToInt32` conversion share the same
  Number plan, including in eligible inlined leaves. The bitwise path
  truncates to a signed 64-bit integer and uses the low 32 bits. Nonfinite
  operands, out-of-range conversions and the sentinel value −2⁶³ cause
  replay. Shift counts use the low five bits. Unsigned shifts can return
  values up to 4,294,967,295.
  Proven constant bitwise operands use immediates. Closed signed-word
  recurrences can use a guarded [integer prefix](jit-codegen.md) before
  the ordinary checked iteration.
  Graviton tracks which slots have converted low words in EAX and R8D.
  At a forward join it keeps a register-to-slot relation only when every
  reachable predecessor agrees. The actual integers can differ by path.
  Inside a basic block, an intermediate word can remain in EAX when its
  XMM copy would be overwritten before any read or exit. The compiler
  retains the tag effects and all guards. Polls see the full Number state.
  See the [measurements](jit-register-buffer-reuse.md#forward-joins-and-temporary-words).
  A cached word is never proof that the original Number was integral or
  that it was a valid array index.
- For a stable receiver, resolve numeric data properties anew before each
  batch. Follow at most 16 prototype links through ordinary objects or
  arrays. Stop on accessors, exotic receivers or a missing property.
  String length counts UTF-16 code units. Indexing borrows Latin-1 or
  UTF-16 storage after checking its representation. A comparison immediately
  consuming an indexed result or one-unit string literal can compare two
  single code units, including fused conditional branches. Examples include
  `s[i] === '가'` and `'a' <= s[i]`. Longer literals stay interpreted. A tag
  keeps such strings distinct from numbers, including lone surrogates.
  The same checks apply to `charAt(i)` and `substring(i, i + 1)`.
  `charCodeAt(i)` loads an unsigned code unit as a Number. These methods
  require the original intrinsic and an in-bounds integer index.
  `s[i].concat('a', 'b').length` can elide the intermediate string for
  one to three single-unit literal arguments. The VM register is restored
  at a poll. General primitive string concatenation uses the VM fast path.
  A global declarative lookup can
  be elided only if the register already holds the same value and the
  current environment rules out dynamic lookup.
- Dense i32 and f64 arrays and private, attached Float32Array, Float64Array,
  Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array,
  Int32Array and Uint32Array views are borrowed through
  the native call. A loop can use `i < view.length` when the first
  descriptor found still holds the original typed array length getter.
  A replaced getter or an exotic prototype triggers interpreter fallback.
  Every index must be an exact nonnegative signed i32 below the current
  view length. The emitter checks this before the load. Sparse arrays,
  shared buffers, out-of-range views and unsupported storage fall back.
- A dense boxed array can be unpacked into a temporary number vector.
  For an adjacent element lookup and named field lookup in the same basic
  block, project read-only numeric fields such as rows[i].price into
  this vector. Both paths cap the snapshot at 65,536 entries and may cost
  O(array length) per batch. Field projection retains the last index to
  restore the original row object at a poll or exit.
- One unconditional numeric store per iteration may target a writable
  own data property of an ordinary object, an existing element of an
  extensible dense numeric array, or one of the nine numeric typed arrays
  listed above. The destination array or view may have up to 65,536
  elements. Independent inputs support `dst[i] = a[i] + b[i] * 2`
  and `obj.sum += a[i] * obj.scale`. Reads through the destination
  register see the private copy. Different roots referring to the same
  array or backing buffer fall back, even for disjoint subarrays.
  Projected record reads, calls, setters and array growth stay on the VM
  path in a loop with a store.
- Destination snapshots cost O(length) per batch. Ordinary arrays
  commit as dense f64 storage. Typed arrays snapshot and commit only
  the bytes of the selected view. Every store uses the element width
  and conversion of the original view, so a later load observes rounded
  Float32 values, wrapped integers or clamped bytes. Nonfinite or
  out-of-range signed 64-bit conversions on the wrapping integer path
  transfer to the interpreter. Shared buffers and BigInt arrays are excluded.

No compiled code stores a heap address between calls. The Number frame
tracks receiver aliases separately from numbers. On a native guard failure, the
emitter reports the number of complete iterations. The runtime discards
the dirty frame and reruns that prefix once from the unchanged VM with
an exact iteration cap. It commits all recovered registers and any buffered
store together and resumes at the failing iteration's header. A failed
recovery or entry guard leaves the original VM state intact.
`LoopStats.recovered_iterations` counts successfully restored iterations. Consecutive
failures increase the retry interval. A successful batch commits the
registers and completed iteration count. Number and integer regions share a promotion policy.
Their fixed XMM allocation is independent of integer register coloring.
Trace recording remains specific to integers. Number tiers share the
expanded operations, array and field layout, call target guard, and
per-operation input checks and output tags. Only executable ownership
changes on promotion. The benchmark pin disables Number promotion.

### Global Math methods

Number loops accept calls to `Math.abs(x)`, `Math.sqrt(x)`,
`Math.fround(x)`, `Math.pow(x, 2)`, `Math.min(x, y)`, `Math.max(x, y)` and
`Math.imul(x, y)`. On x86-64 with SSE4.1 they also
accept `Math.floor(x)`, `Math.ceil(x)` and `Math.trunc(x)`. The latter
three use ROUNDSD with an explicit rounding direction. Square root and
float32 rounding use SSE2. Each batch verifies call limits, the global binding,
the realm's Math object and its own data properties against the original
functions. Shadowed names, accessors and replacements use the VM.
The calls require straight-line argument evaluation with no jumps into
the call sequence. Numeric absolute value clears the IEEE sign bit.
Squaring uses one multiplication in both the VM and generated code.
The VM still performs both JavaScript conversions before this fast path.
For `pow` the JIT requires the literal integer exponent 2.

The planner saves earlier operands before evaluating later ones, including
nested calls such as `Math.max(-30, Math.min(30, a[i]))`. The min and max
emitters handle ties and unordered operands separately to preserve signed
zero and NaN. Inferno also keeps these nodes in its counted loop graph.
The imul emitter truncates guarded numeric inputs to signed 64-bit integers
and multiplies the low words with wrapping 32-bit IMUL. Invalid conversions,
including the ambiguous minimum i64 sentinel, replay in the VM.
For straight-line counted loops without stores or cyclic indexing,
Inferno can encode one constant operand as an immediate. This keeps the
loop index intact for replay when the other conversion fails.
These guards need a live frame and are unavailable for offline compilation.
See the [x86-64 measurements](jit-inline.md) for coverage, compilation costs
and warm execution by backend.

### Leaf calls with one to three arguments and object arrays

A Number region can inline one unconditional ordinary call per iteration.
For calls such as `combine(i + 1, i * 2, i - 5)`, the shared structure map
identifies each argument push. The planner saves each non-final numeric
argument at its push because later expressions may reuse its register.
Object field projection is limited to unary calls. A leaf may also return
a numeric comparison or logical negation. Forward branches after the
result pop are relocated when the leaf expands, allowing loops such as
`if (predicate(i)) sum += i`. The call itself remains unconditional.
For example, a loop may accumulate `f(i)`, `f(rows[i])` or
`f(rows[i % 4])`, where `f` returns `x * 1.25 - 2` or `o.x + o.y`.
A positive constant i32 divisor uses a fast remainder path with a nonnegative
exact i32 dividend, excluding negative zero. For variable divisors and other
constants the compiler accepts signed i32 values, rejects a zero divisor,
uses wide division to avoid the signed overflow trap and restores the sign
of a zero remainder. Other inputs replay in the interpreter.
All three Number emitters use the same expanded plan.

The call target must be invariant in a register or available via a guarded
global binding. A plain function must pass the structure map checks and
fit 32 callee instructions, 24 callee registers and the existing expanded
region limits. The planner substitutes argument values and allocates private
temporaries within the 14 available slots. A backwards liveness pass reuses
a lane after the final read of all aliases, including saved arguments.
Only VM registers are committed. Numeric leaves may use remainder or
return a guarded Math call, including nested calls. For the latter, the
guard checks the extra frame against runtime limits and verifies Math
and its properties in the actual closure's environment.
A leaf can read numeric captures from a declarative environment. The guard
reloads them from the actual function each batch, so closures with the same
code can have different values. Captures share eight fields with projections.
Class constructors, generators, async functions, handlers, nested calls,
dynamic environments and unsupported side effects stay interpreted.
Each batch checks call limits, target code identity and any required data
properties again. `LoopStats.inlined_calls` counts static expanded sites.

The interpreter keeps up to 16 weak shape entries per named property
site and rotates victims when full. Hits verify the live shape and any
prototype shape. A megamorphic phase can therefore cool down again.

For row projections, a 16-entry cache maps shared shapes to own numeric
data slots or inherited numeric values within one scan. For `o[k]` or
`rows[i][k]`, a loop-invariant primitive string key is resolved anew at
each entry. Adjacent projections from the same root are
processed in pairs. The scan borrows each row once and looks up both slot
indices together. A miss performs shape lookup. Unique shapes
bypass insertion. A miss on the receiver uses the guarded prototype walk.
Accessors and proxies cause fallback without invoking JavaScript in the scan.
Separate temporary vectors still hold the projected columns. The cache
expires before native execution and no shape address survives the batch.

### Dense array builtins

For 128 to 65,536 dense numbers, `map`, `filter` and `reduce` can lower a
straight-line callback using the same structure map analysis and Number
emitters. The callback may use numeric arguments, the index, numeric
captures and arithmetic. A filter may end in a comparison. Reduction
requires a numeric initial value and preserves the original order. Holes,
effects and nonnumeric inputs take the standard path. Species creation
precedes the fast path. The result is private until execution succeeds.
Map writes into the final dense numeric buffer. Reduce returns its scalar
directly. Filter compacts its mask in place. If the result uses at most
three quarters of the buffer's capacity, it copies only the surviving
prefix and retains the mask for the next batch. Otherwise it transfers
ownership to the JS result. Each thread retains at most one mask and one
input conversion buffer for dense integers or mixed numeric storage. Each
buffer holds up to 65,536 doubles (512 KiB). Each call refreshes the input
and limits both views to the current length. Only a completed kernel can
publish its output. Failed conversions and reentrant borrows fall back.
An empty, extensible array with the canonical layout can take ownership
of that buffer if doing so preserves its length or grows it. Other species
results still use checked property creation.

A per-thread cache holds at most eight images keyed by operation and weak
structure map identity. These kernels have no VM backedge for promotion.
Inferno first tries a [dense callback selector](../core/engine/src/vm/jit/compiler/inferno/number/batch.rs)
when the expression is independent of the index. Map and filter use four
AVX2 or two SSE2 f64 lanes and a scalar tail. The filter converts
comparison masks to 0.0 or 1.0 before compaction. Reduce uses a single
accumulator in source order. The caller proves that storage is dense,
the limit equals the input length and the output is private. When the
selector declines, Graviton gets the first attempt if available.
Benchmark builds can force each emitter. The normal VM loop counters exclude these kernels.

Dense arrays with writable length can use direct push and pop operations.
A loop that pushes one number onto an empty array and immediately pops it
can forward the number. The guard checks the actual methods, array layout,
extensibility and prototype chain. Both operations must be unconditional
and the intermediate array state must be unobservable.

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

### Payback before Graviton

Only plans with scratch traffic collect timing samples. At most eight
native calls are timed to obtain two samples of at least 128 completed
iterations. Use the faster time per iteration to limit the influence of
scheduler delays. The timer surrounds native execution only. An incomplete
profile keeps the linear allocation.

Consider recoloring after 16,384 committed iterations, at least 65,536
estimated scratch accesses and zero guard miss pressure. The decision
uses the current plan's work, measured compilation time and execution
samples, plus the structure map's instruction count for the loop.
A region replacement resets these inputs. Promotion runs first.

For a linear plan with M static scratch accesses, I bytecode instructions
and measured iteration time T in picoseconds, use the following estimates.

```text
window = min(max(boundary - work, 0), 8 * work)
saved_ps = floor(T / (8 * (I + M))) * removed_accesses
payback = ceil(1000 * cost_ns / saved_ps)
```

Use the current tier 1 promotion threshold for `boundary`, capped at
262,144 iterations. Require positive savings and payback strictly below
the window. The two
factors of eight are independent heuristics. The first limits extrapolation
from a young profile. The second discounts possible savings because memory
operations overlap with other work. It is based on a small integer loop
and needs calibration for other machines. SnakeDance-only builds use the
same nominal deadline. A loop can stop early, and timing noise or a change
of workload can invalidate the prediction.

1. Before building an interference graph, check whether removing every
   scratch access could repay the measured initial compilation cost. Defer
   if the window can still grow, otherwise skip this plan permanently.
2. Greedy coloring prioritizes slots with many references, breaking ties
   by degree. Charge additional writes when a register gains a second
   owner. For a region, compute the smallest access reduction across
   complete paths by walking the forward edges in reverse order. For a
   trace, use the reduction along its recorded path. Reject ties and
   regressions. Charge elapsed analysis plus the initial compilation time
   as a proxy for native emission and executable mapping.
3. Emit only an affordable candidate. Before installing it, recalculate
   payback with the larger of predicted cost and elapsed cost so far.
   An overrun keeps the old executable. There is at most one graph per
   plan. An upgrade preserves the promotion count.

LoopStats exposes cumulative color_precheck_skips, color_attempts,
color_emissions and color_upgrades. The latest plan's color_window and
color_payback count iterations. color_estimate_ns is the pre-emission cost
estimate. color_ns includes all graph attempts, including discarded ones.

Spills and slots sharing a register write through to their private homes.
The entry loads shared slots only when live at the header. Exclusive
registers load on entry and flush on every successful exit. Thus a side
exit sees all slots, including values dead to the remaining native path.
An overflow discards the entire private frame. The VM is unchanged until
a successful return.

## Optimizing tiers

Each tier takes the same validated plan. The shared [x86-64 encoder](../core/engine/src/vm/jit/compiler/x64.rs)
handles instruction bytes, relocations and executable mappings. Common helpers
implement the frame contract, tag tests, numeric conversions and checked view
access. The two optimizing tiers also share local constant folding and tag
proofs. Each backend owns instruction selection, loop layout and exit code.
A failed compilation returns control to the promotion policy.

Number lowering records the in-place counter, writes, branch targets and
direct, cyclic and zero index uses during the existing slot analysis.
These facts belong to the expanded plan derived from the structure map.
They are computed after alias binding, so a new plan also gets new facts.
Graviton uses the recorded index masks. Inferno consumes the same branch
targets, counter, write set and zero-index proofs. The length check still
belongs to each individual view.

| Tier       | Integer selector                                                                                                                            | Number selector                                                                                                                                               |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| SnakeDance | [Linear scan or recoloring](../core/engine/src/vm/jit/compiler/snakedance.rs)                                                               | [Direct SSE2 emission](../core/engine/src/vm/jit/compiler/snakedance/number.rs)                                                                               |
| Graviton   | [Slot cache](../core/engine/src/vm/jit/compiler/graviton.rs)                                                                                | [Two-address selection](../core/engine/src/vm/jit/compiler/graviton/number.rs)                                                                                |
| Inferno    | [Counted loops](../core/engine/src/vm/jit/compiler/inferno.rs) and [general regions](../core/engine/src/vm/jit/compiler/inferno/integer.rs) | [Machine instructions](../core/engine/src/vm/jit/compiler/inferno/number.rs) and [reductions](../core/engine/src/vm/jit/compiler/inferno/number/reduction.rs) |

**SnakeDance** emits one operation at a time and counts completed iterations
in ECX. Number slots have fixed XMM registers. RSI retains the first view's
base. Other views load their base after checking the index. A write mask
accumulated during emission limits
the final spill to modified lanes. The shared encoder uses compact frame
displacements and short backward jumps where possible.

**Graviton** counts down in ECX and reconstructs the completed count on
every exit, including replay. Up to six integer slots get direct register
assignments. Larger plans rank slots by static use count and update cold
slots in the private frame. After a signed comparison proves `a < b`,
incrementing `a` or decrementing `b` by one cannot overflow. A write
invalidates that slot's proof and a branch target clears all such facts.

Number loops cache up to three view bases in RSI, R9 and R10. They hoist
constants and immutable fields into spare XMM registers. When XMM13 is
free it can carry one writable private field until a successful exit.
A copy immediately consumed by arithmetic can fold into that operation.
A conditional jump immediately following a comparison or logical negation
can use the Boolean in EAX. Both optimizations require that no branch
enter the consumer. The VM still receives the result and its tag.

For a loop starting with a single in-place `i++`, Graviton tracks direct
copies of the index through the unconditional prefix. The first actual
access checks the numeric index and seeds R11D. Later iterations increment
it and recheck on signed overflow. For direct indexing, the full conversion
sits outside the loop body and jumps back after a successful check. For `i % k` with a positive constant
and up to two views, R10D can hold the wrapped index across iterations.
The original counter still detects overflow. Each access checks its own
view length, including writes and reads through a destination alias.
Other accesses use the regular checked conversion.

**Inferno** adds local value numbering, copy propagation and backward
liveness analysis. Every side exit and batch boundary observes all slots.
An otherwise dead checked addition can still overflow, so the compiler
keeps it. For short ascending loops with a unit increment, an invariant
bound and no interior branches, Inferno computes the batch size once.
It uses an unsigned distance after a signed comparison, handles up to
four iterations per group and emits a scalar tail. An empty body advances
the counter directly. When the update precedes the test, the update
after iteration 65,536 belongs to the next batch. Other integer plans
use a second register bank for up to sixteen cold integers under pressure.
Short general regions (up to sixteen operations) execute two copies per
poll check. Each copy retains its own branch targets, overflow checks,
iteration count and side exits.

For Number loops Inferno selects a sequence of machine operations before
encoding them. It tracks XMM aliases separately from VM tags and delays
copies until a register is overwritten or control flow merges. It restores
canonical registers at branches and backedges. RIP-relative constants
preserve exact bits and leave the index register available. Only written
slots need to be saved. The selector reuses identical arithmetic without changing the
order of operands. It keeps view addresses in volatile registers for one
batch and can reuse an exact index across loads. In the general kernel each load
still checks the length of its own view. Narrow integer and Uint32 loads clobber the converted index.
Neither optimizer reassociates floating-point expressions or assumes
that signed zero and NaN are absent.

### Counted Number reductions

Graviton and Inferno propagate known tags within a basic block. Numeric
copies can use a register move, and two proven `"number"` tags let the
compiler fold the comparison. Two known code units need no further tag
checks at comparison. A branch target clears that evidence.

Inferno can also build [a local SSA graph](../core/engine/src/vm/jit/compiler/inferno/number/reduction.rs)
for a forward loop with `i++`, a strict upper bound and up to four
views, including any destination aliases. An in-place
increment and a copy/increment/copy sequence are both supported. The
graph shares loads within a view and tracks each view separately.
The graph accepts F64, F32, signed and unsigned 8-, 16- and 32-bit
elements and guarded numeric row projections. Latin-1 and UTF-16 loads
produce code units for comparisons. The prelude can hoist the first code
unit, numeric fields and constants. It also evaluates arithmetic trees of
stable operands once per batch when registers are available. This applies
to JIT and AOT images, with the original operand order preserved.
The loop can use the index in
arithmetic, divide in source order and branch on numeric negation (`!x`).
Conversions from F32 and integers clear the destination register first
to avoid inheriting an upper-lane dependency from the previous iteration.

For a single accumulator updated by adding or subtracting an invariant,
Inferno checks that both operands round-trip through signed i32. With at
most 65,536 iterations per batch, the product and every partial sum have
magnitude below 2⁴⁸. All are exact in binary64. A positive iteration
count preserves the sign of a zero addend. Inferno can therefore replace
the prefix with one multiplication and one addition or subtraction.
Other numeric inputs retain the original sequence of operations.

An inline temporary must have a definition on every path that reads it.
For pure loops Inferno expands forward branches into a decision tree with
at most 15 nodes (eight leaves). Each leaf selects the next accumulator
values. A temporary assigned only on some paths retains its previous bits
and tag on the other paths. The compiler emits expressions needed by
comparisons, writes and backedges. XMM registers are recycled at last use.
Excess register pressure, unsupported operations, unsafe copies and ambiguous
temporary lifetimes leave the general kernel in charge.

Straight-line loops may update a single guarded destination. An indexed
write must use the induction variable. Inferno checks every view length
once, writes the private scratch buffer in program order, and reloads
converted elements after a store even through another view of the same
destination. If integer conversion fails, the kernel reports the number
of completed iterations so the VM can discard scratch and replay them.
The usual runtime checks for aliasing and array layout still apply.

For an own numeric data field, XMM14 holds the current value across
iterations. If the loop overwrites the field without reading it and has
no other loop-carried outputs, only the last assignment in the prefix is
needed. The checked final iteration still executes. Conditional writes,
multiple destinations and unsupported index patterns cannot use this
specialization.

The fast path checks incoming numeric tags and the index once per batch.
The bound may be a literal, a field or a numeric slot with no writes
anywhere in the loop. Both index and bound must be exact integers in
[0, 2³¹ − 1]. Each borrowed view must cover the bound for direct indexing.
For `view[i % k]` with one positive constant divisor, every view must
cover `k` elements. Inferno masks power-of-two indices. For other divisors
it computes the initial remainder once, then increments and wraps the
index. Mixed direct and cyclic indexing stays in the checked kernel.

The fast path uses the smaller of the remaining iterations and the poll
budget, reserving one iteration for the general kernel. This restores
all VM temporaries and tags at a poll or loop exit.
Failed entry checks leave the private frame
unchanged. See the [numeric](jit-reductions.md) and [mixed workload](jit-coverage.md)
comparisons for measurements.

### Code generation and AOT use

Each [integer](../core/engine/src/vm/jit/compiler.rs) and [Number](../core/engine/src/vm/jit/compiler/number.rs) backend produces an internal `Image` containing position-independent SysV x86-64
text with entry offset zero. All local branches are resolved before
`Image::install` copies the bytes into a writable mapping and changes it
to executable. The Number compiler receives a kernel description with
slot counts, operations, checks and view kinds. The runtime owns the call
target guards and supplies fresh view addresses on each invocation.

Each thread retains up to eight retired 4 KiB executable mappings. Larger
images are released directly. Only exclusive ownership of retired code
allows the transition from RX to RW. The installer copies the new image,
fills the unused tail with INT3 and switches back to RX before publication.
A live fallback retained for a tier trial remains outside the pool.

With the optional [Inferno AOT feature](inferno-aot.md), a caller can
compile a guarded loop before the first call and install it in a separate
process. Only trusted local images from the same build are supported.
The loader rebuilds the register mapping from the target's structure map
and reuses the normal VM guards, poll boundaries and rollback path.
An installed block and its dynamic callees can only execute native code
from installed Inferno images. Uncovered code interprets. For the whole
context, call `enable_inferno_aot_only()` before evaluating any source.

## Integer execution and fallback

The only native argument is a pointer to 32 private i32 slots. Native code
cannot call JavaScript, allocate GC objects or hold VM pointers. The returned
integer controls writeback.

| Return value    | VM action                                                 |
| --------------- | --------------------------------------------------------- |
| -1              | Discard the batch, disable this site, resume at the entry |
| 0 through 65535 | Commit values and iteration count, jump to fallthrough    |
| 65536           | Commit values and iteration count, resume at the entry    |

For a guard miss the low 17 bits encode completed iterations and the
upper bits encode one plus the index in the plan's side exit table.

A zero-body exit can still commit the for-loop update. Batch boundaries
also permit a new tier to take over during a single long invocation.
A type mismatch retries after warmup. An invalid initial plan disables the site.
Finite loop budgets, active opcode logging, fuzz builds and asynchronous budgeted
dispatch stay interpreted.

## Adaptive promotion

See the [fixed versus adaptive benchmark](jit-promotion.md) for timings and raw results.

Both integer and Number loops use [the same scheduler](../core/engine/src/vm/jit/runtime/promotion.rs).
This only changes decisions after initial native admission. The default is
`PromotionPolicy::Adaptive`. To reproduce sequential promotion, select
`PromotionPolicy::Fixed` before the first eligible backedge or AOT installation
on the code block. The setter returns false once the profile exists.

```rust,ignore
use boa_engine::vm::PromotionPolicy;
assert!(function.codeblock().set_jit_promotion_policy(PromotionPolicy::Fixed));
```

Fixed mode promotes after 262,144 committed SnakeDance iterations and then
8,388,608 Graviton iterations. Adaptive mode reads the existing region summary
and plan at compilation. It records successful native batch lengths without
a clock read on each batch. The first length initializes a moving average.
Later lengths have half weight. The scheduler tests the following rules on
the next eligible entry, subject to the highest tier built into the engine.

1. For a straight ascending integer loop recognized by Inferno's counted-loop
   matcher or an indexed Number plan without an inlined call, two consecutive
   full batches of 65,536 iterations can promote directly to Inferno.
   Graviton never receives the plan on a successful shortcut.
2. If the average batch length is below 1,024, double the fixed threshold.
   This postpones compilation across many tiny calls.
3. For other inputs, use a weight of `operations + 2 × (blocks − 1) + 2 × calls`
   clamped to 2 through 8. At tier 1 the threshold is the smaller of
   262,144 and `floor(1,048,576 / weight)`, or 131,072 after two full batches.
   At tier 2, use 262,144 for shortcut candidates that reached Graviton
   through shorter calls, otherwise `floor(16,777,216 / weight)`.

Adaptive Number promotion from Graviton also checks setup cost. Count four
units per record view, two for a guarded call or math or string intrinsic,
and one per binding. With nonzero cost the moving average must reach
`clamp(128 × cost / max(1, arithmetic operations), 64, 1024)`. This estimate
is checked again on later entries. A longer batch can unlock Inferno and
the direct SnakeDance shortcut remains available. The [short batch
experiment](jit-surface.md) shows where the heuristic can lose time.

A type or array guard failure or a trace side exit before 128 iterations
clears adaptive history. Long partial batches count toward ordinary promotion
but break the full-batch streak. Replacing a trace with a whole region
recomputes the weight and starts a fresh history. Successful promotion
resets the per-tier history. Cumulative VM counters remain available.

Compilation is synchronous. If direct compilation fails, try Graviton once.
If neither replacement succeeds, keep the live code. A failed destination
is never retried for that plan. Upper tiers reuse the frozen plan, without
decoding the region again. `LoopStats.tier_reuses` counts successful installs
by destination. A single direct promotion gives `[0, 1]` and increments
`direct_inferno`. The pinned Number comparison and preinstalled AOT code
retain their selected backends.

Adaptive Number promotion from Graviton to Inferno can measure a
[short trial](../core/engine/src/vm/jit/compiler/number/trial.rs).
When promotion becomes due with an average batch length of at least
1,024, it collects five Graviton batches, retains that image and times
five Inferno batches. Samples cover the native batch including its frame
and view preparation. Compilation and VM writeback are outside the timer.
All ten batches must have the same length of at least 1,024. Different
lengths, guard failures or recovered batches invalidate the comparison.
If the Inferno median exceeds the Graviton median by more than 8%, restore
the retained image and stop promoting this plan. Each batch is charged
to the tier that actually ran it. `LoopStats.number_tier_trials` counts
candidate installs with a baseline and `number_tier_rollbacks` counts
restorations. Direct jumps, fixed scheduling and pinned tiers skip the trial.

The weights, thresholds and noise margin are experimental. There is no background compilation,
global code-cache budget or arbitrary instruction-level deoptimization.

## Reproduction

Run from the repository root. The summation example reports cold and warm
times. The trace_region example exercises a rare alternative, alternating
branches and register pressure. It checks each against an interpreter run, then
checks 600 calls per function. Both examples report the median and p95 of
the last 100 calls. LoopStats reports native work, guard exits and tier 1
trace and region counts. The compile_ns counters include executable memory
setup, successful tier 1 plan construction and all coloring attempts.
They exclude recording and static map construction.

On supported native builds the pressure case reports decisions over 101
fresh functions. For accepted plans only, it reports median timings for
identical 12,000-iteration calls before and after coloring, plus predicted
payback and window. Untimed calls trigger compilation. The separate
color_ns metric is already included in compile_ns[0]. Compare multiple
processes on the same CPU. These small integer loops do not measure general
JS speed.

```sh
cargo test --locked -p boa_engine --lib --features snakedance vm::jit
cargo test --locked -p boa_engine --lib --features jit-inferno
export CARGO_PROFILE_RELEASE_LTO=false
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
for features in structure-map snakedance jit-graviton jit
do
    cargo run --locked --release -p boa_engine --features "$features" --example snakedance
    cargo run --locked --release -p boa_engine --features "$features" --example trace_region
done
```

## JavaScript workload benchmark

Run from the repository root. Build both binaries with the same toolchain
and release profile. To compare with an older engine, copy only the
js_workloads.rs example to that checkout and rebuild it there.

```sh
export CARGO_PROFILE_RELEASE_LTO=false
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
cargo run --locked --release -p boa_engine --example js_workloads
cargo run --locked --release -p boa_engine --features snakedance --example js_workloads
```

Each case uses a fresh context. Input setup and parsing are outside the
timer. Cold time includes the first call and synchronous JIT compilation.
A finite loop budget forces an interpreter reference call. The benchmark
compares the Number bits on the cold call, three warmups and every timed
call. The ten focused cases use 16,384 iterations per call and 31 timed
calls. Three repository scripts use 11 timed calls each. The reported p95
uses nearest rank. The percentage counts completed native iterations of
the measured function's loops during timed calls. It is neither CPU time
nor coverage of nested callees. Timings include all checks, snapshots,
native execution, writeback and interpreter work. Compilation time and
bailouts are cumulative for the function. WUSTITE_DUMP prints bytecode
to stderr for inspection outside the timed sections.

### Comparing Number backends

On Linux x86-64 the optional `jit-number-bench` feature builds all three
Number emitters into a single executable. It reads `WUSTITE_NUMBER_BACKEND`
once per process on first Number compilation. The default is `snakedance`.
The alternative values `graviton` and `inferno` compile the same Number plan
directly at admission. This setting leaves integer
promotion unchanged. Normal builds ignore it.

All emitters share input validation, snapshots, batch limit, rollback and
commit. Each validates the exact index round trip and unsigned bounds
before accessing a view. No fast math is requested. The three iteration
columns count work committed by each backend during timed calls. Native
coverage must come from the requested tier. The property-call script exercises three
inlined loops. String concatenation remains an interpreter control.

Run from the workspace root with an available CPU selected for taskset.
The following commands assume the default Cargo target directory.

```sh
export CARGO_PROFILE_RELEASE_LTO=false
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
cargo build --locked --release -p boa_engine --example js_workloads
cp target/release/examples/js_workloads target/js_interpreter
cargo build --locked --release -p boa_engine --features jit-number-bench --example js_workloads
taskset -c 2 python3 benches/compare_number.py target/js_interpreter target/release/examples/js_workloads > number.csv
for backend in snakedance graviton inferno
do
    WUSTITE_NUMBER_BACKEND=$backend cargo test --locked -p boa_engine --lib --features jit-number-bench
done
```

The driver rotates process order over eight rounds, reversing the order
after four rounds. Use the median of each case's eight per-process medians.
Compilation includes plan construction and executable setup for the
selected tier. The first case (ema) also pays any lazy process initialization.
The prototype case sums compilation across three loops. These are direct
compilation costs. Automatic promotion could reuse a plan and has separate
transition costs.

### Isolating the effect of inlining

Build the previous SnakeDance engine at e1d59647 with this version of
`core/engine/examples/js_workloads.rs` copied into its examples directory.
Build the current engine with `jit-number-bench` as above. Run from the
current workspace with the paths to those two binaries.

```sh
taskset -c 2 python3 benches/compare_number.py --ablate "$PREVIOUS" "$CURRENT" > ablation.csv
```

Ten rounds rotate five configurations. The previous engine uses SnakeDance.
The no_inline control uses the current SnakeDance emitter with
`WUSTITE_NO_INLINE=1` (only honored by the comparison feature). This keeps
remainder lowering and the shape cache while disabling call expansion.
The other three runs pin the current Number emitters. Each case must match
the interpreter and the expected native tier. Map bytes, instruction counts
and operation sites cover only the measured function, excluding callees,
profiles and executable memory. Map construction precedes the call timer.

### Extended workload comparison

Pass `--extended` to `js_workloads` to prepend five 16,384-iteration cases
to the original suite. They cover eight receiver shapes, single UTF-16
code-unit comparisons, numeric array writes, own property writes and a
binary callback. The store cases overwrite existing slots with deterministic
values so every timed call has the same expected result.

Use `--branches` separately for three-way and four-way decisions and
two consecutive conditionals. With the `jit` feature, `--mid` warms up
eligible workloads for 32 calls to sample medium-length runs and `--hot`
uses 768 calls. Both options leave the adaptive policy in control.
Check the per-tier iteration columns to see which code actually ran.
The interpreter-only string concatenation control keeps three warmups.

Use `--math` for the five additional unary Math methods and `--lengths`
for direct `a[i].length` reads from dense arrays of strings or nested
arrays. String lengths count UTF-16 code units. Projection validates the
rows on each batch and uses the VM for accessors and unsupported rows.

For one-shot timings build the example with `--features jit-timing`.
The CSV adds initial lowering time, per-tier emission and installation
times, installation and reuse counts, and separate recoloring time.
These counters are cumulative, including warmup. The overall timer also
covers bookkeeping outside the measured phases. AOT loading is separate.
The ordinary `jit` build retains only the original aggregate counters.
To isolate mapping reuse, compare separate processes of the same timing
binary with and without `WUSTITE_NO_PAGE_POOL=1` in the environment.

```sh
cargo build --release --locked -p boa_engine --features jit-timing --example js_workloads
target/release/examples/js_workloads --extended --mid
WUSTITE_NO_PAGE_POOL=1 target/release/examples/js_workloads --extended --mid
```

For a before/after comparison, copy the current example into the baseline
checkout and build it there with `jit-inferno`. Save that executable as
`$PREVIOUS`. Use the release settings above in both checkouts. Then run
the following in the current checkout.

```sh
cargo build --locked --release -p boa_engine --features jit-inferno --example js_workloads
cp target/release/examples/js_workloads target/js_adaptive
cargo build --locked --release -p boa_engine --features jit-number-bench --example js_workloads
taskset -c 2 python3 benches/compare_extended.py "$PREVIOUS" target/js_adaptive target/release/examples/js_workloads
```

The driver rotates the starting binary through five rounds, checks results
against the same interpreter references, and reports medians of warm
per-process medians in nanoseconds. Ratios above one favor the new adaptive
build. The three pinned columns include all entry guards and writeback.
The string concatenation script runs in the VM in every configuration.

#### Linux x86-64 results for the extended suite

[Per-case medians](measurements/jit-extended.csv) compare the adaptive
engine at `cbed3aa5` with `b3666146` on an Intel Core Ultra 9 185H using
CPU 2, rustc 1.100.1, release mode, LTO disabled and 16 codegen units.
The table shows microseconds per warm call. Each of the 25 processes
checked all 18 results against the interpreter. The driver verified matching
checksums across binaries.

| Case              | Previous | Adaptive | SnakeDance | Graviton | Inferno |
| ----------------- | -------: | -------: | ---------: | -------: | ------: |
| Eight shapes      |    612.6 |    226.6 |      225.7 |    232.5 |   223.4 |
| UTF-16 comparison |  5,785.6 |    105.8 |      132.1 |    106.1 |   101.7 |
| Array writes      |  2,570.9 |     38.5 |       39.4 |     38.4 |    38.5 |
| Object writes     |  1,786.6 |     15.0 |       14.9 |     14.9 |    14.9 |
| Binary callback   |  4,989.4 |     22.4 |       28.6 |     21.9 |    21.8 |

The geometric mean of previous time divided by current time was 2.95
across the 18 cases and 1.01 across the original 13 alone. Four added
cases previously ran entirely in the interpreter. All five new cases
now exceeded 99% native iterations without bailouts. Across the 18 cases
the same ratios for pinned SnakeDance, Graviton and Inferno were 2.75,
2.96 and 3.09. The pinned results include VM costs. The eight-shape case
exercises the JIT projection cache. It does not isolate interpreter PIC cost.
The VM concatenation script went from 5.98 to 5.56 ms. The adaptive
pixel loop regressed from 53.4 to 56.2 µs and transform from 18.7 to
19.4 µs. These are local microbenchmarks with no statistical significance
test or application-level performance claim.

### Typed array transforms, string literals and predicates

The `--coverage` suite uses seven additional 16,384-iteration loops. It
exercises independent source and destination arrays, an object accumulator,
Float32 store and readback, clamped bytes, a UTF-16 literal scan, logical
negation and an inlined filter predicate. All inputs are created before
timing. The harness resets the accumulator on every call and overwrites
the same destination slots with deterministic values.

Build the same example for both checkouts with **separate Cargo target
directories**. Use `jit-inferno` for the two adaptive builds and
`jit-number-bench` for the current pinned binary. The driver rejects
identical adaptive executables and verifies the interpreter checksums,
native coverage and bailout counts.

```sh
taskset -c 2 python3 benches/compare_extended.py --coverage --raw coverage-raw.csv \
    "$PREVIOUS" "$CURRENT" "$PINNED" > coverage.csv
taskset -c 2 python3 benches/compare_extended.py --raw extended-raw.csv \
    "$PREVIOUS" "$CURRENT" "$PINNED" > extended.csv
```

[Measurements](measurements/jit-transforms) compare `88152305` with
`6a85d01b` using the release settings and hardware above. Each CSV
reports the median of five warm process medians, in nanoseconds. The
two raw files contain 625 case results, including the cold calls,
iteration counts, compilation times, bailout counts and checksums.
An initial cache collision produced identical executables. Those runs
were discarded and the current engine was rebuilt. All three measured
binaries had distinct hashes.

| Workload group | Cases | Adaptive | SnakeDance | Graviton | Inferno |
| -------------- | ----: | -------: | ---------: | -------: | ------: |
| Added coverage |     7 |   84.74× |     78.67× |   85.04× |  84.59× |
| Previous suite |    18 |   1.004× |     0.928× |   1.011× |  1.048× |
| Combined       |    25 |    3.48× |      3.22× |    3.50× |   3.58× |

Each column uses the previous adaptive build as its baseline and the
geometric mean of per-case speedups. The seven new cases went from
zero native iterations to 99.9939% in the timed samples, with no
bailouts. This transition accounts for the large ratios. On the previous
suite the adaptive median for `records` rose from 238.2 to 255.5 µs
and `rows/callback` rose from 448.7 to 463.4 µs. The measurements are
local microbenchmarks and do not identify a cause for those differences.
