//! Immutable, code-block-local metadata for the interpreter and all JIT tiers.
//! PCs are byte offsets. IDs are valid only in the map that issued them.
use crate::vm::opcode::Address;
use std::ops::Range;

mod builder;
pub(crate) mod local;
pub(crate) use local::Maps;
mod facts;
mod integer;
pub use integer::Int32Range;
#[cfg(test)]
mod tests;
mod verify;
pub use facts::*;

macro_rules! id {
    ($name:ident, $doc:literal) => {
        #[doc=$doc]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub struct $name(pub u32);
    };
}
id!(BlockId, "Index into the block table.");
id!(RegionId, "Index into the region table.");
id!(OperationSiteId, "Index into the operation table.");
id!(ValueId, "Index into the definition table.");

/// How control can reach another block. A taken branch need not mean truth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeKind {
    /// Sequential execution, including untaken branches.
    Fallthrough,
    /// Unconditional transfer.
    Jump,
    /// Explicit conditional target.
    Taken,
    /// One jump-table target.
    Table,
    /// Conservative transfer to the innermost enclosing handler.
    Exception,
    /// Continuation after a suspension point.
    Resume,
}

/// A directed control-flow edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    /// Source block.
    pub source: BlockId,
    /// Destination block.
    pub target: BlockId,
    /// Transfer class.
    pub kind: EdgeKind,
}

/// A half-open bytecode interval with no internal branch targets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BasicBlock {
    /// First opcode offset.
    pub start: u32,
    /// First offset after the block.
    pub end: u32,
    successors: Range<u32>,
    predecessors: Range<u32>,
}

/// Region interpretation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionKind {
    /// A loop ending in an unconditional jump to the entry.
    Loop,
    /// The block containing a conditional transfer, excluding its arms.
    Branch,
}

/// Counts over the encoded interval, including nested loops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegionSummary {
    /// Number of decoded instructions.
    pub instructions: u32,
    /// Number of basic blocks.
    pub blocks: u32,
    /// Number of tracked semantic operations.
    pub operations: u32,
    /// Number of explicit call and construction sites.
    pub calls: u32,
    /// Instructions not modeled by the integer lowering, excluding the final jump.
    pub barriers: u32,
}

/// A compiler region. An entry may belong to several regions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    /// Region class.
    pub kind: RegionKind,
    /// Entry byte offset.
    pub head: u32,
    /// Offset of the last opcode.
    pub tail: u32,
    /// Exclusive end byte offset.
    pub end: u32,
    /// Static cost and coverage information.
    pub summary: RegionSummary,
    blocks: Range<u32>,
    instructions: Range<u32>,
}

/// Frozen static analysis shared across tiers. There are no counters or code pointers here.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct StructureMap {
    blocks: Box<[BasicBlock]>,
    edges: Box<[Edge]>,
    incoming: Box<[u32]>,
    regions: Box<[Region]>,
    loops: usize,
    instructions: Box<[InstructionFact]>,
    sites: Box<[OperationSite]>,
    values: Box<[ValueFact]>,
    register_count: u32,
}

impl StructureMap {
    /// Bytes occupied by this map and its frozen slices. Excludes allocator
    /// overhead, Rc counters, temporary builder storage and runtime profiles.
    #[must_use]
    pub fn storage_bytes(&self) -> usize {
        use std::mem::size_of_val;
        size_of_val(self)
            + size_of_val(&*self.blocks)
            + size_of_val(&*self.edges)
            + size_of_val(&*self.incoming)
            + size_of_val(&*self.regions)
            + size_of_val(&*self.instructions)
            + size_of_val(&*self.sites)
            + size_of_val(&*self.values)
    }
    /// Resolve a block identifier.
    #[must_use]
    pub fn block(&self, id: BlockId) -> Option<&BasicBlock> {
        self.blocks.get(id.0 as usize)
    }
    /// Resolve a region identifier.
    #[must_use]
    pub fn region(&self, id: RegionId) -> Option<&Region> {
        self.regions.get(id.0 as usize)
    }
    /// Resolve a semantic operation identifier.
    #[must_use]
    pub fn operation_site(&self, id: OperationSiteId) -> Option<&OperationSite> {
        self.sites.get(id.0 as usize)
    }
    /// Resolve a register definition.
    #[must_use]
    pub fn value(&self, id: ValueId) -> Option<&ValueFact> {
        self.values.get(id.0 as usize)
    }
    /// Contiguous block interval belonging to a region.
    #[must_use]
    pub fn region_blocks(&self, id: RegionId) -> Option<&[BasicBlock]> {
        self.blocks.get(span(&self.region(id)?.blocks))
    }
    /// Basic blocks in bytecode order.
    #[must_use]
    pub fn blocks(&self) -> &[BasicBlock] {
        &self.blocks
    }
    /// All outgoing edges grouped by source.
    #[must_use]
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }
    /// Loop regions in backedge order, then branch regions in bytecode order.
    #[must_use]
    pub fn regions(&self) -> &[Region] {
        &self.regions
    }
    /// Loop regions in the same order as the runtime profile.
    #[must_use]
    pub fn loop_regions(&self) -> &[Region] {
        &self.regions[..self.loops]
    }
    /// Semantic operation sites in instruction order.
    #[must_use]
    pub fn operation_sites(&self) -> &[OperationSite] {
        &self.sites
    }
    /// Register definitions tracked by the analysis.
    #[must_use]
    pub fn values(&self) -> &[ValueFact] {
        &self.values
    }
    /// Facts in bytecode order, one per opcode rather than per byte.
    #[must_use]
    pub fn instruction_facts(&self) -> &[InstructionFact] {
        &self.instructions
    }
    /// Exact instruction lookup. An operand offset returns None.
    #[must_use]
    pub fn instruction_fact(&self, pc: u32) -> Option<&InstructionFact> {
        let i = self.instructions.binary_search_by_key(&pc, |f| f.pc).ok()?;
        self.instructions.get(i)
    }
    /// Lookup by any byte within a block.
    #[must_use]
    pub fn block_by_pc(&self, pc: u32) -> Option<BlockId> {
        let i = self.blocks.partition_point(|b| b.end <= pc);
        self.blocks.get(i).map(|_| BlockId(i as u32))
    }
    /// Returns every region beginning at the specified PC.
    pub fn regions_by_entry_pc(&self, pc: u32) -> impl Iterator<Item = RegionId> + '_ {
        self.regions
            .iter()
            .enumerate()
            .filter(move |(_, r)| r.head == pc)
            .map(|(i, _)| RegionId(i as u32))
    }
    /// Lookup an emitted backedge without examining its bytecode.
    #[must_use]
    pub fn loop_by_tail(&self, pc: u32) -> Option<RegionId> {
        self.loop_regions()
            .binary_search_by_key(&pc, |r| r.tail)
            .ok()
            .map(|i| RegionId(i as u32))
    }
    /// Outgoing edges. Invalid IDs give an empty slice.
    #[must_use]
    pub fn successors(&self, id: BlockId) -> &[Edge] {
        self.blocks
            .get(id.0 as usize)
            .map_or(&[], |b| &self.edges[span(&b.successors)])
    }
    /// Incoming edges, retaining parallel edges and their labels.
    pub fn predecessors(&self, id: BlockId) -> impl Iterator<Item = &Edge> {
        self.blocks
            .get(id.0 as usize)
            .into_iter()
            .flat_map(|b| &self.incoming[span(&b.predecessors)])
            .map(|&i| &self.edges[i as usize])
    }
    /// Instruction facts for a whole region.
    #[must_use]
    pub fn region_instructions(&self, id: RegionId) -> Option<&[InstructionFact]> {
        let r = self.regions.get(id.0 as usize)?;
        self.instructions.get(span(&r.instructions))
    }
    /// Outgoing edges whose targets are outside this region. Return and uncaught
    /// throw have no in-function target.
    pub fn exits(&self, id: RegionId) -> impl Iterator<Item = &Edge> {
        self.regions
            .get(id.0 as usize)
            .into_iter()
            .flat_map(move |r| {
                r.blocks
                    .clone()
                    .flat_map(|i| self.successors(BlockId(i)))
                    .filter(move |e| !r.blocks.contains(&e.target.0))
            })
    }
}

fn span(r: &Range<u32>) -> Range<usize> {
    r.start as usize..r.end as usize
}

#[derive(Default, Debug)]
pub(crate) struct StructureMapBuilder(Vec<(u32, u32, u32)>);
impl StructureMapBuilder {
    pub(crate) fn record(&mut self, head: Address, tail: Address, end: Address) {
        debug_assert!(head <= tail && tail < end);
        debug_assert!(self.0.last().is_none_or(|prev| prev.1 < tail.as_u32()));
        self.0.push((head.as_u32(), tail.as_u32(), end.as_u32()));
    }
}
impl crate::vm::CodeBlock {
    /// Static compilation metadata. Valid for this code block's bytecode only.
    #[must_use]
    pub fn structure_map(&self) -> &StructureMap {
        self.structure_map.inspect(self)
    }
    /// Return loop offsets without forcing a full inspection map.
    pub fn loop_offsets(&self) -> impl ExactSizeIterator<Item = (u32, u32, u32)> + '_ {
        (0..self.structure_map.len()).map(|i| self.structure_map.bounds(i))
    }
}

/// One straight-line call with an explicit receiver, callee, argument and result.
/// Positions index the enclosing region's instruction slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnaryCall {
    /// Position of the callee push.
    pub callee_at: usize,
    /// Callee register at the push.
    pub callee: u32,
    /// Argument register immediately before the call.
    pub argument: u32,
    /// Position of the result pop.
    pub result_at: usize,
    /// VM register receiving the result.
    pub result: u32,
}

/// One balanced call eligible for leaf analysis. This describes only the
/// caller. The target and its expression must be checked separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeafCall {
    /// Position of the callee push in the region.
    pub callee_at: usize,
    /// Callee register at that push.
    pub callee: u32,
    /// Position of the first argument push, before any second expression.
    pub first_at: usize,
    /// First argument register at that push.
    pub argument: u32,
    /// Optional second argument register at its push.
    pub second: Option<u32>,
    /// Position of the second argument push, if present.
    pub second_at: Option<usize>,
    /// Third argument register immediately before the call, if present.
    pub third: Option<u32>,
    /// Position of the result pop.
    pub result_at: usize,
    /// VM register receiving the result.
    pub result: u32,
}

impl StructureMap {
    /// Recognize a single unconditional call with one to three arguments after the loop check.
    /// No incoming transfer may skip a push or enter the argument sequence.
    #[must_use]
    pub fn leaf_call(&self, id: RegionId) -> Option<LeafCall> {
        let site = self.region(id)?;
        if site.kind != RegionKind::Loop || site.summary.calls != 1 {
            return None;
        }
        self.input(id)?.leaf_call()
    }

    /// Return a leaf call candidate only when it takes one explicit argument.
    #[must_use]
    pub fn unary_call(&self, id: RegionId) -> Option<UnaryCall> {
        let c = self.leaf_call(id)?;
        c.second.is_none().then_some(UnaryCall {
            callee_at: c.callee_at,
            callee: c.callee,
            argument: c.argument,
            result_at: c.result_at,
            result: c.result,
        })
    }
    /// Return the expression and register feeding an ordinary return.
    #[must_use]
    pub fn leaf_expression(&self) -> Option<(&[InstructionFact], u32)> {
        self.whole().leaf_expression()
    }

    pub(crate) fn input(&self, id: RegionId) -> Option<Input<'_>> {
        let site = self.region(id)?;
        Some(Input {
            head: site.head,
            tail: site.tail,
            end: site.end,
            summary: site.summary,
            instructions: self.region_instructions(id)?,
            ..self.whole()
        })
    }
    pub(crate) fn whole(&self) -> Input<'_> {
        Input {
            head: 0,
            tail: 0,
            end: 0,
            summary: RegionSummary::default(),
            instructions: &self.instructions,
            values: &self.values,
            sites: &self.sites,
        }
    }
}

/// Borrowed lowering input. Offsets in value and operation IDs refer to
/// the supplied slices. No references escape into the compiled plan.
#[derive(Clone, Copy)]
pub(crate) struct Input<'a> {
    pub head: u32,
    pub tail: u32,
    pub end: u32,
    pub summary: RegionSummary,
    pub instructions: &'a [InstructionFact],
    values: &'a [ValueFact],
    sites: &'a [OperationSite],
}

impl<'a> Input<'a> {
    pub(crate) fn value(&self, id: ValueId) -> Option<&'a ValueFact> {
        self.values.get(id.0 as usize)
    }
    pub(crate) fn operation_site(&self, id: OperationSiteId) -> Option<&'a OperationSite> {
        self.sites.get(id.0 as usize)
    }
    pub(crate) fn leaf_call(&self) -> Option<LeafCall> {
        if self.summary.calls != 1 {
            return None;
        }
        let code = self.instructions;
        debug_assert_eq!(code.first().map(|f| f.pc), Some(self.head));
        debug_assert_eq!(code.last().map(|f| f.pc), Some(self.tail));
        debug_assert!(self.tail < self.end);
        let mut pushes = [(0, 0); 5];
        let mut depth = 0;
        let mut call = None;
        let mut counted = false;
        for (i, f) in code.iter().enumerate() {
            match f.action {
                Action::Count if !counted => counted = true,
                Action::Push(r) if counted && depth < pushes.len() && call.is_none() => {
                    pushes[depth] = (i, r);
                    depth += 1;
                }
                Action::CallOne | Action::CallTwo | Action::CallThree => {
                    if !matches!(
                        (f.action, depth),
                        (Action::CallOne, 3) | (Action::CallTwo, 4) | (Action::CallThree, 5)
                    ) || pushes[depth - 1].0 + 1 != i
                    {
                        return None;
                    }
                    let Action::Pop(result) = code.get(i + 1)?.action else {
                        return None;
                    };
                    call = Some(LeafCall {
                        first_at: pushes[2].0,
                        second: (depth >= 4).then_some(pushes[3].1),
                        second_at: (depth >= 4).then_some(pushes[3].0),
                        third: (depth == 5).then_some(pushes[4].1),
                        callee_at: pushes[1].0,
                        callee: pushes[1].1,
                        argument: pushes[2].1,
                        result_at: i + 1,
                        result,
                    });
                }
                Action::Pop(_) if call.is_some_and(|c| c.result_at == i) => {}
                Action::Jump(_) if i + 1 == code.len() => {}
                // A post-call store can consume an expanded result. The
                // backend still has to prove destination and alias safety.
                Action::StoreNamed { .. } | Action::StoreElement { .. }
                    if call.is_some_and(|c| i > c.result_at) => {}
                // A forward branch following the result cannot skip the call.
                Action::Jump(pc)
                    if call.is_some_and(|c| i > c.result_at) && pc > f.pc && pc <= self.tail => {}
                Action::Compute(op)
                    if call.is_some_and(|c| i > c.result_at)
                        && matches!(self.operation_site(op)?.kind,
                        Operation::JumpIf(pc,_) | Operation::JumpUnlessLess(pc)
                        | Operation::JumpUnlessLessEqual(pc) | Operation::JumpUnlessGreater(pc)
                        | Operation::JumpUnlessGreaterEqual(pc) if pc > f.pc && pc <= self.tail) => {
                }
                Action::Define(_) => {}
                Action::Compute(op) if !counted || self.operation_site(op)?.output.is_some() => {}
                _ => return None,
            }
        }
        call
    }

    /// Return straight-line expression facts and the register feeding the
    /// ordinary return sequence. The consumer must guard argument types,
    /// property reads, function kind and call limits before specialization.
    pub(crate) fn leaf_expression(&self) -> Option<(&'a [InstructionFact], u32)> {
        let end = self
            .instructions
            .iter()
            .position(|f| matches!(f.action, Action::Push(_)))?;
        let (expr, tail) = self.instructions.split_at(end);
        let [
            InstructionFact {
                action: Action::Push(src),
                ..
            },
            InstructionFact {
                action: Action::Pop(dst),
                ..
            },
            InstructionFact {
                action: Action::Result(result),
                ..
            },
            InstructionFact {
                action: Action::CheckReturn,
                ..
            },
            InstructionFact {
                action: Action::Return,
                ..
            },
            ..,
        ] = tail
        else {
            return None;
        };
        if dst != result {
            return None;
        }
        for f in expr {
            match f.action {
                Action::Define(v)
                    if matches!(
                        self.value(v)?.origin,
                        ValueOrigin::Argument(0..=2)
                            | ValueOrigin::Binding(_)
                            | ValueOrigin::Integer(_)
                            | ValueOrigin::NumberBits(_)
                            | ValueOrigin::Move(_)
                    ) => {}
                Action::Compute(s)
                    if expr.last()?.pc == f.pc
                        && (self.operation_site(s)?.kind.is_comparison()
                            || self.operation_site(s)?.kind == Operation::LogicalNot) => {}
                Action::Compute(s)
                    if self.operation_site(s)?.kind.is_numeric_transform()
                        || matches!(
                            self.operation_site(s)?.kind,
                            Operation::Named(_)
                                | Operation::Add
                                | Operation::Sub
                                | Operation::Mul
                                | Operation::Rem
                                | Operation::Div
                        ) => {}
                _ => return None,
            }
        }
        Some((expr, *src))
    }
}
