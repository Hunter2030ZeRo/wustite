//! Lower an observed sequence of bytecode PCs to a side-effect-free native
//! transaction. No VM state is written until all type and branch guards pass.
use super::{
    linear::{self, LANES, Op},
    x64::{Image, Page, Writer},
};
use crate::{
    Context, JsValue,
    vm::{
        CodeBlock,
        jit::structure_map::{Action, Operation as O, ValueOrigin as V, local::Decoded},
    },
};

#[derive(Clone)]
struct Guard {
    lhs: u8,
    rhs: u8,
    miss: u8,
}

pub(in crate::vm::jit) mod calls;
mod nested;

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Register(u32),
    Argument(u32),
    Capture(u32),
    InnerCapture(u32),
    Field {
        base: u32,
        ic: u32,
        previous: Option<u8>,
    },
    Unused,
}

#[derive(Clone, Default)]
struct Plan {
    inputs: Vec<(Source, u8)>,
    writes: Vec<(u32, u8)>,
    ops: Vec<Op>,
    guards: Vec<Guard>,
    fields: u32,
}

impl Plan {
    fn read(&mut self, reg: u32) -> u8 {
        if let Some(&(_, lane)) = self.writes.iter().find(|&&(r, _)| r == reg) {
            return lane;
        }
        self.input(Source::Register(reg))
    }

    fn input(&mut self, source: Source) -> u8 {
        if let Some(index) = self.inputs.iter().position(|&(r, _)| r == source) {
            return self.inputs[index].1;
        }
        let lane = self.push(Op::Load(self.inputs.len()));
        self.inputs.push((source, lane));
        lane
    }

    fn push(&mut self, op: Op) -> u8 {
        let lane = self.ops.len() as u8;
        self.ops.push(op);
        lane
    }

    fn write(&mut self, reg: u32, lane: u8) {
        if let Some(pair) = self.writes.iter_mut().find(|(r, _)| *r == reg) {
            pair.1 = lane;
        } else {
            self.writes.push((reg, lane));
        }
    }

    // A Move of a receiver can be overwritten by its own property read.
    // Resolve to an entry register, never to a register modified by arithmetic.
    fn field(&mut self, block: &CodeBlock, base: u32, ic: u32) -> Option<u8> {
        let base = if let Some(&(_, v)) = self.writes.iter().find(|&&(r, _)| r == base) {
            let Op::Load(i) = self.ops[v as usize] else {
                return None;
            };
            let Source::Register(r) = self.inputs[i].0 else {
                return None;
            };
            r
        } else {
            base
        };
        self.fields += 1;
        // IC sites differ for repeated reads of the same name. A previous
        // value is reusable only after checking receiver identity at entry.
        let name = &block.ic.get(ic as usize)?.name;
        let previous=self.inputs.iter().position(|&(s,_)|matches!(s, Source::Field{ic:old,..} if block.ic[old as usize].name==*name)).map(|i|i as u8);
        Some(self.input(Source::Field { base, ic, previous }))
    }

    fn discard_dead_copies(&mut self) {
        if self.fields == 0 {
            return;
        }
        for (source, v) in &mut self.inputs {
            if matches!(source, Source::Register(_))
                && !self.writes.iter().any(|&(_, lane)| lane == *v)
                && !self.guards.iter().any(|g| g.lhs == *v || g.rhs == *v)
                && !self
                    .ops
                    .iter()
                    .any(|op| matches!(*op,Op::Binary(_,a,b) if a==*v || b==*v))
            {
                *source = Source::Unused;
            }
        }
    }

    fn branch(&mut self, branch: O, lhs: u8, rhs: u8, next: u32, fallthrough: u32) -> Option<()> {
        // Use above/above-or-equal: unordered is false
        // for all four JS numeric relational predicates.
        let (target, lhs, rhs, inclusive) = match branch {
            O::JumpUnlessLess(t) => (t, rhs, lhs, false),
            O::JumpUnlessLessEqual(t) => (t, rhs, lhs, true),
            O::JumpUnlessGreater(t) => (t, lhs, rhs, false),
            O::JumpUnlessGreaterEqual(t) => (t, lhs, rhs, true),
            _ => return None,
        };
        if next != fallthrough && next != target {
            return None;
        }
        if target != fallthrough {
            let miss = match (inclusive, next == target) {
                (false, false) => 0x86,
                (true, false) => 0x82,
                (false, true) => 0x87,
                (true, true) => 0x83,
            };
            self.guards.push(Guard { lhs, rhs, miss });
        }
        Some(())
    }

    fn lower(
        mut self,
        block: &CodeBlock,
        pcs: &[u32],
        end: u32,
        callee: bool,
    ) -> Option<(Self, usize, u32)> {
        let local;
        let full = block.structure_map.full();
        let map = if let Some(full) = full {
            full.whole()
        } else {
            local = Decoded::path(block, pcs, end);
            local.view()
        };
        let linked = !self.ops.is_empty();
        let plan = &mut self;
        let mut arithmetic = 0;
        for (i, &pc) in pcs.iter().enumerate() {
            // Leave room for two new inputs and one result. Long paths
            // continue at the first bytecode not included in this image.
            if !callee && !linked && (i == 20 || plan.ops.len() > LANES - 3) {
                return (arithmetic > 0
                    && arithmetic + plan.guards.len() + plan.fields as usize >= 2)
                    .then_some((self, i, pc));
            }
            if plan.ops.len() > usize::from(u8::MAX) - 3 {
                return None;
            }
            let next = pcs.get(i + 1).copied().unwrap_or(end);
            let fallthrough = block.bytecode.next_instruction(pc as usize).1 as u32;
            let fact = if let Some(full) = full {
                full.instruction_fact(pc)?
            } else {
                &map.instructions[i]
            };
            let (dst, lane) = match fact.action {
                Action::Define(id) => {
                    let def = map.value(id)?;
                    let lane = match def.origin {
                        V::Move(src) => plan.read(src.register),
                        V::Argument(i) if callee => plan.input(Source::Argument(i)),
                        V::Binding(i) if callee => plan.input(Source::Capture(i)),
                        V::Integer(x) => plan.push(Op::Literal(f64::from(x).to_bits())),
                        V::NumberBits(bits) => plan.push(Op::Literal(bits)),
                        _ => return None,
                    };
                    (def.register, lane)
                }
                Action::Compute(id) => {
                    let op = map.operation_site(id)?;
                    if let O::Named(ic) = op.kind
                        && !callee
                    {
                        if next != fallthrough {
                            return None;
                        }
                        let lane = plan.field(block, op.lhs.register, ic)?;
                        plan.write(map.value(op.output?)?.register, lane);
                        continue;
                    }
                    let lhs = plan.read(op.lhs.register);
                    let rhs = plan.read(op.rhs?.register);
                    let kind = match op.kind {
                        O::Add => 0x58,
                        O::Sub => 0x5c,
                        O::Mul => 0x59,
                        O::Div => 0x5e,
                        branch => {
                            plan.branch(branch, lhs, rhs, next, fallthrough)?;
                            continue;
                        }
                    };
                    arithmetic += 1;
                    (
                        map.value(op.output?)?.register,
                        plan.push(Op::Binary(kind, lhs, rhs)),
                    )
                }
                _ => return None,
            };
            if next != fallthrough {
                return None;
            }
            plan.write(dst, lane);
        }
        (arithmetic > 0
            && (callee || linked || arithmetic + plan.guards.len() + plan.fields as usize >= 2)
            && plan.inputs.len() <= LANES
            && plan.writes.len() <= LANES)
            .then_some((self, pcs.len(), end))
    }

    // Two opposite arms can share an entry only with identical inputs,
    // comparison operands and VM destinations. A native return code then
    // selects the continuation PC, with no second probe or value conversion.
    fn paired(&self, other: &Self, tier: usize) -> Option<Image> {
        let ([a], [b]) = (self.guards.as_slice(), other.guards.as_slice()) else {
            return None;
        };
        if a.lhs != b.lhs
            || a.rhs != b.rhs
            || a.miss ^ 1 != b.miss
            || a.lhs > 1
            || a.rhs > 1
            || self.inputs != other.inputs
            || self.inputs.len() > LANES
            || self.writes.len() > LANES
            || !self
                .inputs
                .iter()
                .all(|(src, _)| matches!(src, Source::Register(_)))
            || !self
                .writes
                .iter()
                .map(|p| p.0)
                .eq(other.writes.iter().map(|p| p.0))
        {
            return None;
        }
        let mut w = Writer::new(vec![0xf3, 0x0f, 0x1e, 0xfa]);
        w.scalar(0x10, 0, 0);
        w.scalar(0x10, 1, 8);
        w.xmm(0x66, 0x2e, a.lhs, a.rhs);
        let second = w.jcc(a.miss);
        for (tag, plan) in [(1, self), (2, other)] {
            if plan.ops.len() > LANES || !plan.ops.starts_with(&[Op::Load(0), Op::Load(1)]) {
                return None;
            }
            if tag == 2 {
                w.bind(second, w.0.len());
            }
            let names = linear::emit_tail(&mut w, &plan.ops, tier, 0, 2);
            for (i, &(_, lane)) in plan.writes.iter().enumerate() {
                w.scalar(0x11, names[lane as usize], 8 * i);
            }
            w.0.extend([0xb8, tag, 0, 0, 0, 0xc3]);
        }
        Some(w.finish())
    }

    fn emit(&self, tier: usize) -> Option<Image> {
        // Moves can alias one lane to many destinations. Bound both sides
        // of the private scratch ABI even for a truncated recording.
        if self.inputs.len() > LANES || self.writes.len() > LANES {
            return None;
        }
        let mut w = Writer::new(vec![0xf3, 0x0f, 0x1e, 0xfa]);
        let short;
        let linked;
        let names: &[u8] = if self.ops.len() <= LANES {
            short = linear::emit(&mut w, &self.ops, tier, 0);
            &short
        } else {
            let live = self
                .writes
                .iter()
                .map(|&(_, v)| v)
                .chain(self.guards.iter().flat_map(|g| [g.lhs, g.rhs]));
            linked = linear::linked(&mut w, &self.ops, tier, live)?;
            &linked
        };
        let mut exits = Vec::new();
        for g in &self.guards {
            w.xmm(0x66, 0x2e, names[g.lhs as usize], names[g.rhs as usize]);
            exits.push(w.jcc(g.miss));
        }
        for (i, &(_, lane)) in self.writes.iter().enumerate() {
            w.scalar(0x11, names[lane as usize], 8 * i);
        }
        w.0.extend([0xb8, 1, 0, 0, 0, 0xc3]);
        if !exits.is_empty() {
            for site in exits {
                w.bind(site, w.0.len());
            }
            w.0.extend([0x31, 0xc0, 0xc3]);
        }
        Some(w.finish())
    }
}

pub(in crate::vm::jit) struct Trace {
    plan: Plan,
    page: Page,
    end: u32,
    pub(in crate::vm::jit) len: usize,
    pub(in crate::vm::jit) tier: usize,
    hits: u32,
    continuation: Option<Box<[u32]>>,
    alternate: Option<Box<(Plan, u32)>>,
    pub(in crate::vm::jit) linked: bool,
    pub(in crate::vm::jit) receiver_checks: u32,
}

pub(in crate::vm::jit) enum Outcome {
    Hit(u32),
    Branch,
    Type,
}

impl Trace {
    pub(in crate::vm::jit) fn compile(
        ctx: &Context,
        pcs: &[u32],
        end: u32,
        tier: usize,
    ) -> Option<Self> {
        let block = &ctx.vm.frame().code_block;
        let (mut plan, len, stop) = Plan::default().lower(block, pcs, end, false)?;
        let continuation =
            (len < pcs.len()).then(|| pcs[len..].iter().copied().chain([end]).collect());
        plan.discard_dead_copies();
        // Avoid installing numeric traces for string concatenations.
        for &(source, _) in &plan.inputs {
            let Source::Register(reg) = source else {
                continue;
            };
            if !plan.writes.iter().any(|&(r, _)| r == reg) {
                ctx.vm.get_register(reg as usize).as_number()?;
            }
        }
        let page = plan.emit(tier)?.install()?;
        Some(Self {
            plan,
            page,
            end: stop,
            continuation,
            alternate: None,
            linked: false,
            receiver_checks: 0,
            len,
            tier,
            hits: 0,
        })
    }

    pub(in crate::vm::jit) fn pair(&mut self, other: &Self) -> bool {
        if self.alternate.is_some()
            || self.len != other.len
            || self.continuation.is_some()
            || other.continuation.is_some()
            || self.linked
        {
            return false;
        }
        let Some(page) = self
            .plan
            .paired(&other.plan, self.tier)
            .and_then(|image| image.install())
        else {
            return false;
        };
        self.page = page;
        self.alternate = Some(Box::new((other.plan.clone(), other.end)));
        true
    }

    pub(in crate::vm::jit) fn paired(&self) -> bool {
        self.alternate.is_some()
    }

    pub(in crate::vm::jit) fn fields(&self) -> u32 {
        self.plan.fields
    }

    pub(in crate::vm::jit) fn run(&mut self, block: &CodeBlock, regs: &mut [JsValue]) -> Outcome {
        let mut values = [0.; LANES];
        if self.plan.fields != 0 {
            let Some(checks) = self.plan.gather_fields(block, regs, &mut values) else {
                return Outcome::Type;
            };
            self.receiver_checks = checks;
            return self.execute(regs, &mut values);
        }
        for (slot, &(source, _)) in values.iter_mut().zip(&self.plan.inputs) {
            let value = match source {
                Source::Register(reg) => regs[reg as usize].as_number(),
                Source::Unused => continue,
                _ => return Outcome::Type,
            };
            let Some(x) = value else {
                return Outcome::Type;
            };
            *slot = x;
        }
        self.execute(regs, &mut values)
    }

    fn execute(&mut self, regs: &mut [JsValue], values: &mut [f64; LANES]) -> Outcome {
        // SAFETY: the live RX page takes this private LANES-element f64
        // array via SysV RDI. Input and output counts are both bounded
        // by LANES. No VM pointers escape into generated code.
        let ok = unsafe {
            std::mem::transmute::<*const u8, unsafe extern "C" fn(*mut f64) -> u32>(
                self.page.as_ptr(),
            )(values.as_mut_ptr())
        };
        if ok == 0 {
            return Outcome::Branch;
        }
        for (&(reg, _), &value) in self.plan.writes.iter().zip(values.iter()) {
            regs[reg as usize] = value.into();
        }
        self.hits = self.hits.saturating_add(1);
        Outcome::Hit(if ok == 2 {
            self.alternate.as_ref().expect("paired image").1
        } else {
            self.end
        })
    }

    // The head was already executed. Keep its old continuation PC on this
    // visit. Subsequent entries can run both observed segments in one image.
    fn link(&mut self, block: &CodeBlock) -> Option<()> {
        let tail = self.continuation.take()?;
        let (&end, pcs) = tail.split_last()?;
        let (mut plan, len, end) = self.plan.clone().lower(block, pcs, end, false)?;
        plan.discard_dead_copies();
        // Never make a hot prefix depend on an untested branch in its tail.
        if plan.guards.len() != self.plan.guards.len() {
            return None;
        }
        let page = plan.emit(self.tier)?.install()?;
        self.page = page;
        self.plan = plan;
        self.len += len;
        self.end = end;
        self.linked = true;
        Some(())
    }

    pub(in crate::vm::jit) fn promote(&mut self, block: &CodeBlock) -> bool {
        if self.hits == 32 && self.continuation.is_some() {
            return self.link(block).is_some();
        }
        if cfg!(feature = "jit-number-bench") {
            return false;
        }
        let tier = match self.hits {
            256 if cfg!(feature = "jit-graviton") => 1,
            4096 if cfg!(feature = "jit-inferno") => 2,
            _ => return false,
        };
        // Pay for an RX mapping only when eliminating redundant definitions.
        let candidate = if let Some(other) = &self.alternate {
            self.plan.paired(&other.0, tier)
        } else {
            self.plan.emit(tier)
        };
        if let Some(image) = candidate
            && image.0.len() < self.page.len()
            && let Some(page) = image.install()
        {
            self.page = page;
            self.tier = tier;
            return true;
        }
        false
    }
}

impl Plan {
    // The group lasts only as long as this immutable object borrow. Never
    // retain a pointer, a shape or a property value between transactions.
    fn gather_fields(
        &self,
        block: &CodeBlock,
        regs: &[JsValue],
        values: &mut [f64; LANES],
    ) -> Option<u32> {
        use crate::{JsObject, object::shape::slot::SlotAttributes};
        let mut i = 0;
        let mut checks = 0;
        while i < self.inputs.len() {
            let Source::Field { base, .. } = self.inputs[i].0 else {
                match self.inputs[i].0 {
                    Source::Register(r) => values[i] = regs[r as usize].as_number()?,
                    Source::Unused => {}
                    _ => return None,
                }
                i += 1;
                continue;
            };
            let object = regs[base as usize].as_object()?;
            if !object.is_ordinary() {
                return None;
            }
            let receiver = object.try_borrow().ok()?;
            if !receiver.shape().is_shared() {
                return None;
            }
            checks += 1;
            let first = i;
            while let Some(&(source, _)) = self.inputs.get(i) {
                if source == Source::Unused {
                    i += 1;
                    continue;
                }
                let Source::Field {
                    base: r,
                    ic,
                    previous,
                } = source
                else {
                    break;
                };
                if r != base && !JsObject::equals(&object, &regs[r as usize].as_object()?) {
                    break;
                }
                if let Some(slot) = previous
                    && usize::from(slot) >= first
                {
                    values[i] = values[slot as usize];
                    i += 1;
                    continue;
                }
                let (shape, slot) = block.ic[ic as usize].get(receiver.shape())?;
                if !slot.attributes.is_cacheable() || slot.attributes.is_accessor_descriptor() {
                    return None;
                }
                let index = slot.index as usize;
                values[i] = if slot.attributes.contains(SlotAttributes::PROTOTYPE) {
                    let prototype = shape.prototype()?;
                    if !prototype.is_ordinary() {
                        return None;
                    }
                    let owner = prototype.try_borrow().ok()?;
                    if !owner.shape().is_shared() {
                        return None;
                    }
                    owner.properties().storage.get(index)?.as_number()?
                } else {
                    receiver.properties().storage.get(index)?.as_number()?
                };
                i += 1;
            }
        }
        Some(checks)
    }
}
