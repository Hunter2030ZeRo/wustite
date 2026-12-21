# Wustite structure map

The map belongs to one Boa CodeBlock. The interpreter, SnakeDance and the
optimizing tiers can use its IDs without compiling or running a function.
The standalone feature does not require a native backend.

```sh
cargo run --locked -p boa_engine --features structure-map --example structure_map
cargo test --locked -p boa_engine --features structure-map --lib vm::jit::structure_map
```

## Construction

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

| Query | Meaning |
| --- | --- |
| instruction_fact(pc) | Exact opcode boundary, with no entry for an operand byte |
| block_by_pc(pc) | Block containing this byte |
| successors / predecessors | Directed edges, retaining parallel table entries |
| regions_by_entry_pc(pc) | Every loop or conditional block beginning here |
| loop_by_tail(pc) | Binary search on the ordered backedges used by dispatch |
| region_blocks / region_instructions | Borrowed slices with no copying |
| exits(id) | Edges reaching an in-function block outside the selected region |
| operation_site / value | Static operands and register definitions |
| storage_bytes() | Map header and retained table contents, excluding allocator and runtime overhead |

A branch region is the decision block. Its arms can contain loops or other
branches. A loop region spans the emitted byte range through the closing
jump. It does not claim dominance or single-entry properties. For example,
the initial jump of a for loop can skip the update on its first iteration.

## Evidence and execution

A definition is a write at one PC. A register may have many definitions.
Integer constants establish exact i32 values. Copies forward local evidence.
Arguments have unknown types. Arithmetic sites carry an i32 specialization
candidate that needs operand checks and signed overflow handling. JavaScript
addition can concatenate strings, and increment may convert its source.
Number constants retain their bit patterns. Multiplication and division
carry guarded Number candidates. Named properties, length, indexed reads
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

## Cost and scope

Static analysis is eager whenever structure-map is enabled, even for cold
functions. The default build omits the map. The native profile allocates its
per-loop state lazily. The compile_ns counter measures plan construction and
native compilation, excluding recording, byte compilation and static map construction.
Measure end-to-end startup separately before drawing speedup conclusions.

This first version limits value propagation to one block. It does not yet
implement inter-block fixed-point analysis, escape analysis, alias analysis
of objects, precise side effects, complete live-in sets or deoptimization
snapshots. Unsupported opcodes stay opaque. Static information cannot be
used to elide runtime guards without a new proof.
