//! Keep only loop boundaries until a consumer requests detailed facts.
//! The code block owns the immutable index. Mutable profiles stay separate.
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
use super::RegionId;
use super::{StructureMap, StructureMapBuilder};
use crate::vm::{CodeBlock, Handler, opcode::Bytecode};
use std::cell::OnceCell;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Policy {
    Eager,
    #[cfg(feature = "snakedance")]
    Direct,
    #[cfg(feature = "jit-map-bench")]
    Selective,
    Adaptive,
}

pub(crate) fn policy() -> Policy {
    if !cfg!(all(
        feature = "snakedance",
        target_arch = "x86_64",
        target_os = "linux"
    )) {
        return Policy::Eager;
    }
    #[cfg(feature = "jit-map-bench")]
    {
        static MODE: std::sync::OnceLock<Policy> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| match std::env::var("WUSTITE_MAP").as_deref() {
            Ok("direct") => Policy::Direct,
            Ok("eager") => Policy::Eager,
            Ok("selective") => Policy::Selective,
            Ok("adaptive") | Err(_) => Policy::Adaptive,
            _ => panic!("expected direct, eager, selective or adaptive"),
        })
    }
    #[cfg(not(feature = "jit-map-bench"))]
    Policy::Adaptive
}

#[derive(Debug, Default)]
pub(crate) struct Maps {
    offsets: Box<[(u32, u32, u32)]>,
    full: OnceCell<Box<StructureMap>>,
}

impl StructureMapBuilder {
    pub(crate) fn freeze(self, code: &Bytecode, regs: u32, handlers: &[Handler]) -> Maps {
        if policy() == Policy::Eager {
            Maps {
                full: OnceCell::from(Box::new(self.finish(code, regs, handlers))),
                ..Default::default()
            }
        } else {
            Maps {
                offsets: self.0.into_boxed_slice(),
                ..Default::default()
            }
        }
    }
}

impl Maps {
    pub(crate) fn inspect(&self, block: &CodeBlock) -> &StructureMap {
        self.full.get_or_init(|| {
            Box::new(StructureMapBuilder(self.offsets.to_vec()).finish(
                &block.bytecode,
                block.register_count,
                &block.handlers,
            ))
        })
    }
    pub(crate) fn full(&self) -> Option<&StructureMap> {
        self.full.get().map(Box::as_ref)
    }
    pub(crate) fn len(&self) -> usize {
        self.full()
            .map_or(self.offsets.len(), |m| m.loop_regions().len())
    }
    pub(crate) fn bounds(&self, i: usize) -> (u32, u32, u32) {
        if let Some(m) = self.full() {
            let l = &m.loop_regions()[i];
            (l.head, l.tail, l.end)
        } else {
            self.offsets[i]
        }
    }
    #[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
    pub(crate) fn find(&self, tail: u32) -> Option<RegionId> {
        if let Some(m) = self.full() {
            m.loop_by_tail(tail)
        } else {
            self.offsets
                .binary_search_by_key(&tail, |l| l.1)
                .ok()
                .map(|i| RegionId(i as u32))
        }
    }
}

#[cfg(feature = "jit-map-bench")]
impl CodeBlock {
    /// Bytes of static tables, including any hot region facts held for widening.
    #[must_use]
    pub fn jit_metadata_bytes(&self) -> usize {
        let maps = &self.structure_map;
        let mut bytes = size_of_val(&*maps.offsets);
        if let Some(m) = maps.full() {
            assert_eq!(policy(), Policy::Eager, "unexpected inspection");
            bytes += m.storage_bytes();
        }
        #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
        {
            bytes += self.jit_profile.retained_bytes();
        }
        bytes
    }
}

#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
mod decode {
    use super::super::{
        Action, Input, InstructionFact, Operation, RegionId, RegionSummary, builder, facts::Facts,
    };
    #[cfg(feature = "jit-map-bench")]
    use super::super::{OperationSite, ValueFact};
    use super::CodeBlock;
    pub(crate) fn action(block: &CodeBlock, pc: u32) -> Action {
        let (i, _) = block.bytecode.next_instruction(pc as usize);
        Facts::default().record(pc, &i)
    }

    pub(crate) struct Decoded {
        bounds: (u32, u32, u32),
        summary: RegionSummary,
        ops: Vec<InstructionFact>,
        facts: Facts,
    }

    impl Decoded {
        // Preserve the observed order, excluding untaken arms. Consumers must
        // validate each edge and guard the observed branch direction.
        pub(crate) fn path(block: &CodeBlock, pcs: &[u32], end: u32) -> Self {
            let mut facts = Facts::default();
            let ops = pcs
                .iter()
                .map(|&pc| {
                    let (i, _) = block.bytecode.next_instruction(pc as usize);
                    InstructionFact {
                        pc,
                        action: facts.record(pc, &i),
                    }
                })
                .collect();
            Self {
                bounds: (pcs[0], pcs[pcs.len() - 1], end),
                summary: RegionSummary::default(),
                ops,
                facts,
            }
        }
        pub(crate) fn leaf(block: &CodeBlock) -> Option<Self> {
            Self::read(block, (0, 0, block.bytecode.bytes.len() as u32), 32, false)
        }
        pub(crate) fn region(block: &CodeBlock, id: RegionId, limit: usize) -> Option<Self> {
            let offsets = block.structure_map.bounds(id.0 as usize);
            Self::read(block, offsets, limit, true)
        }
        fn read(
            block: &CodeBlock,
            bounds: (u32, u32, u32),
            limit: usize,
            is_loop: bool,
        ) -> Option<Self> {
            let (head, _, end) = bounds;
            let mut ops = Vec::with_capacity(((end - head) as usize / 8 + 1).min(limit));
            let mut facts = Facts::default();
            let mut totals = [0; 3];
            let mut pc = head;
            let mut leaders = Vec::new();
            while pc < end {
                if ops.len() == limit {
                    return None;
                }
                let (i, next) = block.bytecode.next_instruction(pc as usize);
                let action = facts.record(pc, &i);
                let fact = InstructionFact { pc, action };
                builder::tally(&fact, &facts.sites, &facts.values, &mut totals);
                // Only supported control transfers can reach Number lowering.
                // Do not propagate register definitions through a branch or join.
                let target = match action {
                    Action::Jump(t) => Some(t),
                    Action::Compute(s) => match facts.sites[s.0 as usize].kind {
                        Operation::JumpIf(t, _)
                        | Operation::JumpUnlessLess(t)
                        | Operation::JumpUnlessLessEqual(t)
                        | Operation::JumpUnlessGreater(t)
                        | Operation::JumpUnlessGreaterEqual(t) => Some(t),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(t) = target {
                    if t > head && t < end {
                        leaders.push(t);
                    }
                    if next < end as usize {
                        leaders.push(next as u32);
                    }
                }
                ops.push(fact);
                pc = next as u32;
            }
            if pc != end {
                return None;
            }
            for h in &block.handlers {
                for p in [h.start.as_u32(), h.end.as_u32()] {
                    if p > head && p < end {
                        leaders.push(p);
                    }
                }
            }
            leaders.sort_unstable();
            leaders.dedup();
            let summary = RegionSummary {
                instructions: ops.len() as u32,
                blocks: 1 + leaders.len() as u32,
                operations: totals[0],
                calls: totals[1],
                barriers: totals[2].checked_sub(u32::from(is_loop))?,
            };
            facts.resolve(&ops, leaders.into_iter(), block.register_count);
            Some(Self {
                bounds,
                summary,
                ops,
                facts,
            })
        }
        #[cfg(feature = "jit-map-bench")]
        pub(crate) fn bytes(&self) -> usize {
            size_of_val(self)
                + self.ops.capacity() * size_of::<InstructionFact>()
                + self.facts.values.capacity() * size_of::<ValueFact>()
                + self.facts.sites.capacity() * size_of::<OperationSite>()
        }
        pub(crate) fn view(&self) -> Input<'_> {
            let (head, tail, end) = self.bounds;
            Input {
                head,
                tail,
                end,
                summary: self.summary,
                instructions: &self.ops,
                values: &self.facts.values,
                sites: &self.facts.sites,
            }
        }
    }
}
#[cfg(all(feature = "snakedance", target_arch = "x86_64", target_os = "linux"))]
pub(crate) use decode::{Decoded, action};

#[cfg(feature = "jit-map-bench")]
impl CodeBlock {
    /// Total retained bytes for a script and the functions it declares.
    #[must_use]
    pub fn jit_script_metadata_bytes(&self) -> usize {
        self.jit_metadata_bytes()
            + self
                .constants
                .iter()
                .filter_map(|c| {
                    if let crate::vm::Constant::Function(f) = c {
                        Some(f.jit_script_metadata_bytes())
                    } else {
                        None
                    }
                })
                .sum::<usize>()
    }
}
