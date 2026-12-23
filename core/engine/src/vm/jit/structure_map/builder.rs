use super::{
    Action, BasicBlock, BlockId, Edge, EdgeKind, InstructionFact, Operation, OperationSite, Region,
    RegionKind, RegionSummary, StructureMap, StructureMapBuilder, ValueFact, ValueOrigin,
    facts::Facts,
};
use crate::vm::{Handler, Instruction as I, InstructionIterator, opcode::Bytecode};

#[derive(Default)]
struct Flow {
    leaders: Vec<u32>,
    // Only explicit transfers and terminators need a temporary record.
    transfers: Vec<(u32, Transfer)>,
}
enum Transfer {
    Jump(u32),
    Branch(u32),
    Table(Vec<u32>),
    Stop,
    Resume,
}
impl Flow {
    fn record(&mut self, pc: u32, next: u32, inst: &I) {
        let transfer = match inst {
            I::Jump { address } => Transfer::Jump(address.as_u32()),
            I::JumpIfTrue { address, .. }
            | I::JumpIfFalse { address, .. }
            | I::JumpIfNotUndefined { address, .. }
            | I::JumpIfNullOrUndefined { address, .. }
            | I::JumpIfNotLessThan { address, .. }
            | I::JumpIfNotLessThanOrEqual { address, .. }
            | I::JumpIfNotGreaterThan { address, .. }
            | I::JumpIfNotGreaterThanOrEqual { address, .. }
            | I::JumpIfNotEqual { address, .. }
            | I::LogicalAnd { address, .. }
            | I::LogicalOr { address, .. }
            | I::Coalesce { address, .. }
            | I::Case { address, .. }
            | I::TemplateLookup { address, .. } => Transfer::Branch(address.as_u32()),
            I::JumpTable { addresses, .. } => {
                Transfer::Table(addresses.iter().map(|a| a.as_u32()).collect())
            }
            I::Return
            | I::Throw { .. }
            | I::ReThrow
            | I::ThrowNewTypeError { .. }
            | I::ThrowNewReferenceError { .. }
            | I::DeleteSuperThrow => Transfer::Stop,
            I::Await { .. }
            | I::GeneratorYield { .. }
            | I::AsyncGeneratorYield { .. }
            | I::Generator
            | I::AsyncGenerator => Transfer::Resume,
            _ => return,
        };
        self.leaders.push(next);
        match &transfer {
            Transfer::Jump(target) | Transfer::Branch(target) => self.leaders.push(*target),
            Transfer::Table(targets) => self.leaders.extend_from_slice(targets),
            _ => {}
        }
        self.transfers.push((pc, transfer));
    }

    fn finish(
        mut self,
        map: &mut StructureMap,
        end: u32,
        handlers: &[Handler],
    ) -> Vec<(u32, u32, u32)> {
        self.leaders.extend([0, end]);
        for h in handlers {
            self.leaders.extend([h.start.as_u32(), h.end.as_u32()]);
        }
        self.leaders.sort_unstable();
        self.leaders.dedup();
        let offsets = self.leaders;
        let mut blocks = Vec::with_capacity(offsets.len() - 1);
        let mut edges = Vec::new();
        let mut incoming = vec![0u32; offsets.len() - 1];
        let mut transfers = self.transfers.into_iter().peekable();
        let mut branches = Vec::new();
        for (i, pair) in offsets.windows(2).enumerate() {
            let (start, stop) = (pair[0], pair[1]);
            let first = edges.len() as u32;
            let mut edge = |target: u32, kind: EdgeKind| {
                if target == end {
                    return;
                }
                let index = offsets
                    .binary_search(&target)
                    .expect("target must be a leader");
                incoming[index] += 1;
                edges.push(Edge {
                    source: BlockId(i as u32),
                    target: BlockId(index as u32),
                    kind,
                });
            };
            match transfers.next_if(|(pc, _)| *pc < stop) {
                Some((_, Transfer::Stop)) => {}
                Some((_, Transfer::Resume)) => edge(stop, EdgeKind::Resume),
                Some((_, Transfer::Jump(t))) => edge(t, EdgeKind::Jump),
                Some((pc, Transfer::Branch(t))) => {
                    branches.push((start, pc, stop));
                    edge(t, EdgeKind::Taken);
                    edge(stop, EdgeKind::Fallthrough);
                }
                Some((pc, Transfer::Table(targets))) => {
                    branches.push((start, pc, stop));
                    for t in targets {
                        edge(t, EdgeKind::Table);
                    }
                    edge(stop, EdgeKind::Fallthrough);
                }
                None => edge(stop, EdgeKind::Fallthrough),
            }
            // Split at both handler boundaries, then mirror CodeBlock::find_handler.
            if let Some(h) = handlers.iter().rev().find(|h| h.contains(start)) {
                edge(h.handler().as_u32(), EdgeKind::Exception);
            }
            blocks.push(BasicBlock {
                start,
                end: stop,
                successors: first..edges.len() as u32,
                predecessors: 0..0,
            });
        }
        let mut pos = 0;
        for (b, n) in blocks.iter_mut().zip(&mut incoming) {
            b.predecessors = pos..pos + *n;
            *n = pos;
            pos = b.predecessors.end;
        }
        let mut index = vec![0; edges.len()];
        for (i, e) in edges.iter().enumerate() {
            let cursor = &mut incoming[e.target.0 as usize];
            index[*cursor as usize] = i as u32;
            *cursor += 1;
        }
        map.blocks = blocks.into_boxed_slice();
        map.edges = edges.into_boxed_slice();
        map.incoming = index.into_boxed_slice();
        branches
    }
}

impl StructureMapBuilder {
    pub(crate) fn finish(self, code: &Bytecode, regs: u32, handlers: &[Handler]) -> StructureMap {
        let mut flow = Flow::default();
        let mut facts = Facts::default();
        let mut instructions = Vec::new();
        let mut it = InstructionIterator::new(code);
        while let Some((offset, _, inst)) = it.next() {
            let pc = offset as u32;
            flow.record(pc, it.pc() as u32, &inst);
            instructions.push(InstructionFact {
                pc,
                action: facts.record(pc, &inst),
            });
        }
        let mut map = StructureMap {
            register_count: regs,
            loops: self.0.len(),
            instructions: instructions.into_boxed_slice(),
            ..Default::default()
        };
        let branches = flow.finish(&mut map, code.bytes.len() as u32, handlers);
        facts.resolve(&map.instructions, map.blocks.iter().map(|b| b.start), regs);
        map.values = facts.values.into_boxed_slice();
        map.sites = facts.sites.into_boxed_slice();
        if !self.0.is_empty() || !branches.is_empty() {
            map.build_regions(self.0, branches);
        }
        debug_assert_eq!(map.verify(), Ok(()));
        map
    }
}

impl StructureMap {
    fn build_regions(&mut self, loops: Vec<(u32, u32, u32)>, branches: Vec<(u32, u32, u32)>) {
        // Prefix sums keep nested loop summaries independent of nesting depth.
        let mut counts = Vec::with_capacity(self.instructions.len() + 1);
        let mut total = [0u32; 3];
        counts.push(total);
        for f in &self.instructions {
            tally(f, &self.sites, &self.values, &mut total);
            counts.push(total);
        }
        self.regions = loops
            .into_iter()
            .chain(branches)
            .enumerate()
            .map(|(i, (head, tail, end))| {
                let is_loop = i < self.loops;
                let kind = if is_loop {
                    RegionKind::Loop
                } else {
                    RegionKind::Branch
                };
                let start = self.instructions.partition_point(|f| f.pc < head);
                let stop = self.instructions.partition_point(|f| f.pc < end);
                let first = self.blocks.partition_point(|b| b.start < head) as u32;
                let last = self.blocks.partition_point(|b| b.start < end) as u32;
                let [ops_before, calls_before, barriers_before] = counts[start];
                let [ops_after, calls_after, barriers_after] = counts[stop];
                let summary = RegionSummary {
                    instructions: (stop - start) as u32,
                    blocks: last - first,
                    operations: ops_after - ops_before,
                    calls: calls_after - calls_before,
                    barriers: barriers_after - barriers_before - u32::from(is_loop),
                };
                Region {
                    kind,
                    head,
                    tail,
                    end,
                    summary,
                    blocks: first..last,
                    instructions: start as u32..stop as u32,
                }
            })
            .collect();
    }
}

pub(super) fn tally(
    f: &InstructionFact,
    sites: &[OperationSite],
    values: &[ValueFact],
    total: &mut [u32; 3],
) {
    match f.action {
        Action::Compute(id) => {
            total[0] += 1;
            let kind = sites[id.0 as usize].kind;
            if kind.is_comparison()
                || matches!(kind, Operation::LogicalNot | Operation::TypeOf)
                || matches!(kind, Operation::JumpIf(..))
                || kind.is_numeric_transform()
                || matches!(
                    kind,
                    Operation::Element
                        | Operation::Named(_)
                        | Operation::Length(_)
                        | Operation::Rem
                        | Operation::Mul
                        | Operation::Div
                )
            {
                total[2] += 1;
            }
        }
        Action::Call | Action::CallZero | Action::CallOne | Action::CallTwo | Action::CallThree => {
            total[1] += 1;
            total[2] += 1;
        }
        Action::Jump(_)
        | Action::Opaque
        | Action::Discard
        | Action::StoreNamed { .. }
        | Action::StoreElement { .. }
        | Action::Push(_)
        | Action::Pop(_)
        | Action::Result(_)
        | Action::Return
        | Action::CheckReturn => total[2] += 1,
        Action::Define(id)
            if !matches!(
                values[id.0 as usize].origin,
                ValueOrigin::Integer(_) | ValueOrigin::Move(_)
            ) =>
        {
            total[2] += 1;
        }
        Action::Define(_) | Action::Count => {}
    }
}
