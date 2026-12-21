//! Immutable, code-block-local metadata for the interpreter and all JIT tiers.
//! PCs are byte offsets. IDs are valid only in the map that issued them.
use crate::vm::opcode::Address;
use std::ops::Range;

mod builder;
mod facts;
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
    pub fn block(&self, id: BlockId) -> Option<&BasicBlock> {
        self.blocks.get(id.0 as usize)
    }
    /// Resolve a region identifier.
    pub fn region(&self, id: RegionId) -> Option<&Region> {
        self.regions.get(id.0 as usize)
    }
    /// Resolve a semantic operation identifier.
    pub fn operation_site(&self, id: OperationSiteId) -> Option<&OperationSite> {
        self.sites.get(id.0 as usize)
    }
    /// Resolve a register definition.
    pub fn value(&self, id: ValueId) -> Option<&ValueFact> {
        self.values.get(id.0 as usize)
    }
    /// Contiguous block interval belonging to a region.
    pub fn region_blocks(&self, id: RegionId) -> Option<&[BasicBlock]> {
        self.blocks.get(span(&self.region(id)?.blocks))
    }
    /// Basic blocks in bytecode order.
    pub fn blocks(&self) -> &[BasicBlock] {
        &self.blocks
    }
    /// All outgoing edges grouped by source.
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }
    /// Loop regions in backedge order, then branch regions in bytecode order.
    pub fn regions(&self) -> &[Region] {
        &self.regions
    }
    /// Loop regions in the same order as the runtime profile.
    pub fn loop_regions(&self) -> &[Region] {
        &self.regions[..self.loops]
    }
    /// Semantic operation sites in instruction order.
    pub fn operation_sites(&self) -> &[OperationSite] {
        &self.sites
    }
    /// Register definitions tracked by the analysis.
    pub fn values(&self) -> &[ValueFact] {
        &self.values
    }
    /// Facts in bytecode order, one per opcode rather than per byte.
    pub fn instruction_facts(&self) -> &[InstructionFact] {
        &self.instructions
    }
    /// Exact instruction lookup. An operand offset returns None.
    pub fn instruction_fact(&self, pc: u32) -> Option<&InstructionFact> {
        let i = self.instructions.binary_search_by_key(&pc, |f| f.pc).ok()?;
        self.instructions.get(i)
    }
    /// Lookup by any byte within a block.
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
    pub fn loop_by_tail(&self, pc: u32) -> Option<RegionId> {
        self.loop_regions()
            .binary_search_by_key(&pc, |r| r.tail)
            .ok()
            .map(|i| RegionId(i as u32))
    }
    /// Outgoing edges. Invalid IDs give an empty slice.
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
        &self.structure_map
    }
    /// Returns (entry, backward jump, fallthrough) bytecode offsets in emission order.
    #[must_use]
    pub fn loop_offsets(&self) -> impl ExactSizeIterator<Item = (u32, u32, u32)> + '_ {
        self.structure_map
            .loop_regions()
            .iter()
            .map(|l| (l.head, l.tail, l.end))
    }
}
