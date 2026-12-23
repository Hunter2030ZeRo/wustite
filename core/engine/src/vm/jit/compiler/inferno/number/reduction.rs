//! Counted Number loops. The checked kernel runs the last iteration
//! so every VM temporary and tag is materialized at the poll. Only the
//! private property and scratch views can change before batch commit.
use super::{Binary, Frame, Inst, Kernel, Kind, N, O, Unary, VIEW_BASE, View, Writer};
use crate::vm::jit::compiler::number::typed_kind;
use std::mem::offset_of;

type Id = usize;

// IDs below N are incoming VM slots. New definitions share identical
// expressions, including repeated reads from the immutable view at i.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expr {
    // A read after a store must observe the converted value in scratch.
    Element(u8, bool),
    Store(u8, Id),
    Property,
    Induction,
    // Shift a known low word (or the induction variable itself) by i.
    Shift(O, Option<u32>),
    First(u8),
    Field(u8),
    Constant(u64),
    Unary(Unary, Id),
    Binary(O, Id, Id),
    Extremum(bool, Id, Id),
    Imul(Id, u32),
}

#[derive(Clone, Copy)]
struct Condition {
    lhs: Id,
    rhs: Id,
    otherwise: u8,
}

#[derive(Clone, Copy)]
enum Value {
    Number(Id),
    Row(Id),
    Unit(Id),
    Index,
    Modulo(i32),
    Name,
    Boolean(bool),
    Predicate(Condition),
    Opaque,
}

#[derive(Clone, Copy)]
struct State {
    slots: [Value; N],
    written: u16,
}

impl State {
    fn set(&mut self, d: u8, value: Value) {
        self.slots[d as usize] = value;
        self.written |= 1 << d;
    }
}

enum Flow {
    Complete,
    Branch(Condition, usize, usize),
}

#[derive(Clone, Copy)]
enum Bound {
    Field(usize),
    Slot(usize),
    Literal(i32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Address {
    Direct,
    Cyclic(i32),
}

// Preorder decision tree. The true edge falls through and the false edge
// points to another entry. A leaf selects one operand of each phi.
enum Exit {
    Test(Condition, usize),
    Leaf(Vec<(u8, Id)>),
}

struct Reduction {
    index: u8,
    bound: Bound,
    address: Option<Address>,
    inputs: u16,
    partial: u16,
    nodes: Vec<Expr>,
    outputs: u16,
    exits: Vec<Exit>,
    property: Option<Id>,
    stored: bool,
}

fn copy(op: Inst) -> Option<(u8, u8)> {
    match op {
        Inst::Move(d, s) | Inst::CopyPrimitive(d, s) => Some((d, s)),
        _ => None,
    }
}

impl Reduction {
    fn read(kernel: Kernel<'_>) -> Option<Self> {
        if kernel.slots > kernel.width || kernel.width > N || kernel.arrays.len() > VIEW_BASE.len()
        {
            return None;
        }
        // Recognize i++ followed by the strict i < bound test. Check the
        // actual bound against the live view length on every entry.
        // The frontend can increment in place or retain the old and new
        // values in two temporaries. Both forms must update the tested slot.
        let (index, step) = match (kernel.facts.counter, kernel.ops) {
            (Some(index), _) => (index, 1),
            (None, &[first, Inst::Math(O::Inc, inc, src, _), update, ..]) => {
                let (tmp, index) = copy(first)?;
                if src != tmp || copy(update)? != (index, inc) || [tmp, inc].contains(&index) {
                    return None;
                }
                (index, 3)
            }
            _ => return None,
        };
        if index as usize >= kernel.slots {
            return None;
        }
        // The bound must be identical for every iteration of the prefix.
        // Inline scratch has no entry value. Even a conditional write to
        // the bound disqualifies the slot form.
        let invariant = |slot: u8| {
            (slot as usize) < kernel.slots
                && kernel.roots & (1 << slot) == 0
                && kernel.facts.counter != Some(slot)
                && kernel.facts.writes & (1 << slot) == 0
        };
        let (bound, header) = match kernel.ops[step..] {
            [
                Inst::Move(alias, root),
                Inst::Field(len, field),
                Inst::Unless(lhs, rhs, false, usize::MAX),
                ..,
            ] if (lhs, rhs) == (len, index)
                && kernel.roots & (1 << root) != 0
                && ![alias, len].contains(&index) =>
            {
                (Bound::Field(field as usize), 2)
            }
            [
                Inst::Field(len, field),
                Inst::Unless(lhs, rhs, false, usize::MAX),
                ..,
            ] if (lhs, rhs) == (len, index) && len != index => (Bound::Field(field as usize), 1),
            [
                Inst::Set(len, bits),
                Inst::Unless(lhs, rhs, false, usize::MAX),
                ..,
            ] if (lhs, rhs) == (len, index) && len != index => {
                let limit = f64::from_bits(bits) as i32;
                if limit < 0 || f64::from(limit).to_bits() != bits {
                    return None;
                }
                (Bound::Literal(limit), 1)
            }
            [Inst::Unless(lhs, rhs, false, usize::MAX), ..] if rhs == index && invariant(lhs) => {
                (Bound::Slot(lhs as usize), 0)
            }
            [op, Inst::Unless(lhs, rhs, false, usize::MAX), ..] if rhs == index && lhs != index => {
                let (d, src) = copy(op)?;
                if d != lhs || !invariant(src) {
                    return None;
                }
                (Bound::Slot(src as usize), 1)
            }
            _ => return None,
        };
        let mut state = State {
            // Inliner scratch has no incoming VM value. Require an explicit
            // definition on every path before it can feed the SSA graph.
            slots: std::array::from_fn(|i| {
                if i < kernel.slots {
                    Value::Number(i)
                } else {
                    Value::Opaque
                }
            }),
            written: 0,
        };
        for op in &kernel.ops[..step + header] {
            state.set(op.destination()?, Value::Opaque);
        }
        state.set(index, Value::Index);
        let mut graph = Self {
            index,
            bound,
            address: None,
            inputs: 0,
            partial: 0,
            nodes: Vec::new(),
            outputs: 0,
            exits: Vec::new(),
            property: None,
            stored: false,
        };
        let mut leaves = Vec::new();
        graph.paths(kernel, state, step + header + 1, &mut leaves)?;
        // A failed conversion replays the completed prefix using EAX as
        // the current linear index. Do not speculate across a branch or
        // combine this with stores, cyclic indices or property updates.
        if graph
            .nodes
            .iter()
            .any(|n| matches!(n, Expr::Imul(..) | Expr::Unary(Unary::Clz32, _)))
            && (graph.stored
                || graph.property.is_some()
                || matches!(graph.address, Some(Address::Cyclic(_)))
                || graph.exits.len() != 1)
        {
            return None;
        }
        let visible = (1u16 << kernel.slots) - 1;
        for leaf in &leaves {
            if !matches!(leaf.slots[index as usize], Value::Index) {
                return None;
            }
            graph.partial |= (leaf.written ^ leaves[0].written) & visible;
        }
        // A conditionally assigned temporary may enter as undefined. If
        // its incoming value is never consumed, carry its bits and clear
        // the tag only on paths where the numeric assignment executes.
        graph.partial &= !graph.inputs;
        graph.inputs |= graph.partial;
        if graph.inputs & kernel.roots != 0 {
            return None;
        }
        // Only incoming values that change need a backedge copy. Collect
        // those copies per leaf in the same order as the depth-first walk.
        for i in 0..kernel.slots {
            if graph.inputs & (1 << i) == 0
                || leaves
                    .iter()
                    .all(|leaf| matches!(leaf.slots[i], Value::Number(id) if id == i))
            {
                continue;
            }
            graph.outputs |= 1 << i;
        }
        let copies = graph.exits.iter_mut().filter_map(|exit| match exit {
            Exit::Leaf(copies) => Some(copies),
            Exit::Test(..) => None,
        });
        for (copies, state) in copies.zip(leaves) {
            for (i, slot) in state.slots[..kernel.slots].iter().enumerate() {
                if graph.outputs & (1 << i) != 0 {
                    let Value::Number(src) = *slot else {
                        return None;
                    };
                    copies.push((i as u8, src));
                }
            }
        }
        if matches!(graph.address, Some(Address::Cyclic(_)))
            && (graph.property.is_some()
                || graph
                    .nodes
                    .iter()
                    .any(|n| matches!(n, Expr::Induction | Expr::Shift(..))))
        {
            return None;
        }
        // XMM14 holds either the field accumulator or the absolute-value mask.
        if graph.nodes.contains(&Expr::Property) && graph.property.is_none()
            || graph.property.is_some()
                && graph
                    .nodes
                    .iter()
                    .any(|n| matches!(n, Expr::Unary(Unary::Abs, _)))
        {
            return None;
        }
        (graph.outputs != 0 || graph.stored || graph.property.is_some()).then_some(graph)
    }

    fn paths(
        &mut self,
        kernel: Kernel<'_>,
        mut state: State,
        pc: usize,
        leaves: &mut Vec<State>,
    ) -> Option<()> {
        // Bound code size and compile time even for repeated diamonds.
        if self.exits.len() >= 15 {
            return None;
        }
        match self.walk(kernel, &mut state, pc)? {
            Flow::Complete => {
                self.exits.push(Exit::Leaf(Vec::new()));
                leaves.push(state);
            }
            Flow::Branch(test, yes, no) => {
                // Speculate only pure, guarded computations. Never move a
                // store from an untaken arm into the unconditional body.
                if self.property.is_some() || self.stored {
                    return None;
                }
                let at = self.exits.len();
                self.exits.push(Exit::Test(test, 0));
                self.paths(kernel, state, yes, leaves)?;
                self.exits[at] = Exit::Test(test, self.exits.len());
                self.paths(kernel, state, no, leaves)?;
            }
        }
        Some(())
    }

    fn define(&mut self, expr: Expr) -> Id {
        let id = self
            .nodes
            .iter()
            .position(|e| *e == expr)
            .unwrap_or_else(|| {
                self.nodes.push(expr);
                self.nodes.len() - 1
            });
        N + id
    }

    fn constant_word(&self, id: Id) -> Option<u32> {
        let Expr::Constant(bits) = *self.nodes.get(id.checked_sub(N)?)? else {
            return None;
        };
        let n = f64::from_bits(bits);
        (n > i64::MIN as f64 && n < -(i64::MIN as f64)).then_some(n as i64 as u32)
    }

    fn number(&mut self, v: Value) -> Option<Id> {
        if matches!(v, Value::Index) {
            return Some(self.define(Expr::Induction));
        }
        let Value::Number(id) = v else { return None };
        if id < N {
            self.inputs |= 1 << id;
        }
        Some(id)
    }

    fn operands(&mut self, a: Value, b: Value, units: bool) -> Option<(Id, Id)> {
        if units {
            let (Value::Unit(a), Value::Unit(b)) = (a, b) else {
                return None;
            };
            Some((a, b))
        } else {
            Some((self.number(a)?, self.number(b)?))
        }
    }

    fn walk(&mut self, k: Kernel<'_>, state: &mut State, mut pc: usize) -> Option<Flow> {
        while pc < k.ops.len() {
            let op = k.ops[pc];
            let get = |r: u8| state.slots[r as usize];
            let next = pc + 1;
            let result = match op {
                Inst::Nop => {
                    pc = next;
                    continue;
                }
                Inst::Jump(t) if t >= next && t <= k.ops.len() => {
                    pc = t;
                    continue;
                }
                Inst::Move(_, s) if k.roots & (1 << s) != 0 => Value::Opaque,
                Inst::Move(_, s) | Inst::CopyPrimitive(_, s) => {
                    let v = get(s);
                    if !matches!(v, Value::Index | Value::Modulo(_)) {
                        self.number(v)?;
                    }
                    v
                }
                Inst::ReadBack(_) => {
                    let id = self.property.unwrap_or_else(|| self.define(Expr::Property));
                    Value::Number(id)
                }
                Inst::StoreField(src)
                    if self.exits.is_empty() && !self.stored && self.property.is_none() =>
                {
                    self.property = Some(self.number(get(src))?);
                    pc = next;
                    continue;
                }
                Inst::StoreIndex(src, view, key)
                    if self.exits.is_empty() && !self.stored && self.property.is_none() =>
                {
                    if !matches!(get(key), Value::Index)
                        || !matches!(k.arrays.get(view as usize)?.1, Kind::Scratch(_))
                        || *self.address.get_or_insert(Address::Direct) != Address::Direct
                    {
                        return None;
                    }
                    let value = self.number(get(src))?;
                    self.nodes.push(Expr::Store(view, value));
                    self.stored = true;
                    pc = next;
                    continue;
                }
                Inst::Field(_, f) => Value::Number(self.define(Expr::Field(f))),
                // The prefix guards a nonnegative i32 counter and the live
                // view length. Only a contiguous low mask wraps like modulo.
                Inst::Word(O::BitAnd, _, key, mask)
                    if (0..i32::MAX).contains(&mask)
                        && ((mask + 1) as u32).is_power_of_two()
                        && matches!(get(key), Value::Index) =>
                {
                    Value::Modulo(mask + 1)
                }
                Inst::Rem(_, key, divisor) if divisor > 0 && matches!(get(key), Value::Index) => {
                    Value::Modulo(divisor)
                }
                Inst::Index(_, view, key)
                    if matches!(get(key), Value::Number(id) if id >= N && self.nodes[id - N] == Expr::Constant(0))
                        && matches!(k.arrays.get(view as usize)?.1, Kind::Latin1 | Kind::Utf16) =>
                {
                    // All views must be nonempty for a nonzero prefix.
                    Value::Unit(self.define(Expr::First(view)))
                }
                Inst::Index(_, view, key) => {
                    let address = match get(key) {
                        Value::Index => Address::Direct,
                        Value::Modulo(n) => Address::Cyclic(n),
                        _ => return None,
                    };
                    if *self.address.get_or_insert(address) != address {
                        return None;
                    }
                    let kind = k.arrays.get(view as usize)?.1;
                    let id = self.define(Expr::Element(
                        view,
                        self.stored && matches!(kind, Kind::Scratch(_)),
                    ));
                    match kind {
                        // The checked final iteration must refresh last[view]
                        // for any row object visible to the VM at the poll.
                        Kind::Records(_) if !self.exits.is_empty() => return None,
                        Kind::Records(_) => Value::Row(id),
                        Kind::Latin1 | Kind::Utf16 => Value::Unit(id),
                        _ => Value::Number(id),
                    }
                }
                Inst::Project(_, s) => {
                    let Value::Row(id) = get(s) else { return None };
                    Value::Number(id)
                }
                Inst::Not(_, s) => {
                    // UCOMISD sets ZF for either zero and for NaN.
                    Value::Predicate(Condition {
                        lhs: self.number(get(s))?,
                        rhs: self.define(Expr::Constant(0)),
                        otherwise: 0x85,
                    })
                }
                Inst::Unit(_, u) => {
                    Value::Unit(self.define(Expr::Constant(f64::from(u).to_bits())))
                }
                Inst::Set(_, bits) => Value::Number(self.define(Expr::Constant(bits))),
                Inst::Intrinsic(..) => Value::Opaque,
                Inst::NumberLiteral(_) => Value::Name,
                Inst::TypeOfNumber(r) => {
                    self.number(get(r))?;
                    Value::Name
                }
                Inst::CompareNames(v, _, a, b)
                    if matches!((get(a), get(b)), (Value::Name, Value::Name)) =>
                {
                    Value::Boolean(v)
                }
                Inst::Unary(op, _, s) => {
                    let a = self.number(get(s))?;
                    Value::Number(self.define(Expr::Unary(op, a)))
                }
                Inst::Math(
                    kind @ (O::ShiftLeft | O::ShiftRight | O::UnsignedShiftRight),
                    _,
                    a,
                    b,
                ) if matches!(get(b), Value::Index) => {
                    let value = match get(a) {
                        Value::Index => None,
                        Value::Number(id) => Some(self.constant_word(id)?),
                        _ => return None,
                    };
                    Value::Number(self.define(Expr::Shift(kind, value)))
                }
                Inst::Binary(Binary::Imul, _, a, b) => {
                    let lhs = self.number(get(a))?;
                    let rhs = self.number(get(b))?;
                    let (value, k) = self
                        .constant_word(rhs)
                        .map(|k| (lhs, k))
                        .or_else(|| self.constant_word(lhs).map(|k| (rhs, k)))?;
                    Value::Number(self.define(Expr::Imul(value, k)))
                }
                Inst::Binary(op @ (Binary::Min | Binary::Max), _, a, b) => {
                    let lhs = self.number(get(a))?;
                    let rhs = self.number(get(b))?;
                    Value::Number(self.define(Expr::Extremum(op == Binary::Min, lhs, rhs)))
                }
                Inst::Math(O::Pos, _, src, _) => Value::Number(self.number(get(src))?),
                Inst::Math(kind @ (O::Inc | O::Dec), _, src, _) => {
                    let lhs = self.number(get(src))?;
                    let one = self.define(Expr::Constant(1f64.to_bits()));
                    let op = if kind == O::Inc { O::Add } else { O::Sub };
                    Value::Number(self.define(Expr::Binary(op, lhs, one)))
                }
                Inst::Math(kind @ (O::Add | O::Sub | O::Mul | O::Div), _, a, b) => {
                    let lhs = self.number(get(a))?;
                    let rhs = self.number(get(b))?;
                    Value::Number(self.define(Expr::Binary(kind, lhs, rhs)))
                }
                Inst::Compare(kind, _, a, b) | Inst::CompareUnits(kind, _, a, b) => {
                    let units = matches!(op, Inst::CompareUnits(..));
                    let (a, b) = self.operands(get(a), get(b), units)?;
                    let (lhs, rhs, otherwise) = match kind {
                        O::GreaterThan => (a, b, 0x86),
                        O::GreaterThanOrEq => (a, b, 0x82),
                        O::LessThan => (b, a, 0x86),
                        O::LessThanOrEq => (b, a, 0x82),
                        // Both operands are finite UTF-16 code units, so
                        // unordered comparisons are impossible here.
                        O::Eq | O::StrictEq if units => (a, b, 0x85),
                        O::NotEq | O::StrictNotEq if units => (a, b, 0x84),
                        _ => return None,
                    };
                    Value::Predicate(Condition {
                        lhs,
                        rhs,
                        otherwise,
                    })
                }
                Inst::Truth(r, truth, t) if t >= next && t <= k.ops.len() => {
                    let (yes, no) = if truth { (t, next) } else { (next, t) };
                    match get(r) {
                        Value::Boolean(v) => {
                            pc = if v { yes } else { no };
                            continue;
                        }
                        Value::Predicate(test) => return Some(Flow::Branch(test, yes, no)),
                        _ => return None,
                    }
                }
                Inst::Unless(a, b, equal, t) | Inst::UnlessUnits(a, b, equal, t)
                    if t >= next && t <= k.ops.len() =>
                {
                    let (lhs, rhs) =
                        self.operands(get(a), get(b), matches!(op, Inst::UnlessUnits(..)))?;
                    let test = Condition {
                        lhs,
                        rhs,
                        otherwise: if equal { 0x82 } else { 0x86 },
                    };
                    return Some(Flow::Branch(test, next, t));
                }
                _ => return None,
            };
            state.set(op.destination()?, result);
            pc = next;
        }
        Some(Flow::Complete)
    }
}

fn binary(w: &mut Writer, op: O, d: u8, a: u8, b: u8) -> Option<()> {
    let opcode = match op {
        O::Add => 0x58,
        O::Sub => 0x5c,
        O::Mul => 0x59,
        O::Div => 0x5e,
        _ => return None,
    };
    w.scalar_binary(opcode, d, a, b);
    Some(())
}

// Entry and backedge values keep their XMM homes. Allocate only values
// reachable from a phi or the branch, recycling temporaries at last use.
impl Reduction {
    fn body(&self, w: &mut Writer, arrays: &[(u8, Kind)], fail: &mut Vec<usize>) -> Option<usize> {
        let end = N + self.nodes.len();
        let mut last = vec![0; end];
        for exit in &self.exits {
            match exit {
                Exit::Test(test, _) => {
                    last[test.lhs] = end;
                    last[test.rhs] = end;
                }
                Exit::Leaf(copies) => {
                    for &(_, src) in copies {
                        last[src] = end;
                    }
                }
            }
        }
        if let Some(value) = self.property {
            last[value] = end;
        }
        for (i, node) in self.nodes.iter().enumerate().rev() {
            let id = N + i;
            if matches!(node, Expr::Store(..)) {
                last[id] = end;
            }
            if last[id] == 0 {
                continue;
            }
            match *node {
                Expr::Store(_, value) => last[value] = last[value].max(id),
                Expr::Property
                | Expr::Element(..)
                | Expr::Constant(_)
                | Expr::Induction
                | Expr::Shift(..)
                | Expr::Field(_)
                | Expr::First(_) => {}
                Expr::Unary(_, a) | Expr::Imul(a, _) => last[a] = last[a].max(id),
                Expr::Binary(_, a, b) | Expr::Extremum(_, a, b) => {
                    last[a] = last[a].max(id);
                    last[b] = last[b].max(id);
                }
            }
        }
        let mut regs: Vec<u8> = (0..N as u8).collect();
        let mut free_at = [0; N];
        regs.resize(end, u8::MAX);
        // Constants survive backedges. Save the live index around MOVABS.
        let mut saved_index = false;
        for (i, node) in self.nodes.iter().enumerate() {
            if matches!(node, Expr::Constant(_) | Expr::Field(_) | Expr::First(_))
                && last[N + i] != 0
            {
                let r = (0..N).find(|&r| self.inputs & (1 << r) == 0 && free_at[r] == 0)?;
                regs[N + i] = r as u8;
                free_at[r] = end;
                last[N + i] = end;
                if !saved_index && matches!(node, Expr::First(_) | Expr::Constant(1..)) {
                    w.mov(8, 0);
                    saved_index = true;
                }
                match *node {
                    Expr::Constant(bits) => w.literal(r as u8, bits),
                    Expr::First(view) => {
                        // R8D holds the original address index across the prelude.
                        w.rr(0x31, 0, 0);
                        w.load_element(arrays[view as usize].1, r as u8, VIEW_BASE[view as usize]);
                    }
                    Expr::Field(field) => w.scalar(
                        0x10,
                        r as u8,
                        offset_of!(Frame, fields) + 8 * field as usize,
                    ),
                    _ => unreachable!(),
                }
            }
        }
        if saved_index {
            w.mov(0, 8);
        }
        // Only preloaded operands and unchanged incoming slots are stable.
        // Keep two temporaries free for the ordinary loop allocator. Never
        // move a view read, an accumulator update or a property across a poll.
        for (i, node) in self.nodes.iter().enumerate() {
            let Expr::Binary(op, a, b) = *node else {
                continue;
            };
            let stable = |id: usize| {
                if id < N {
                    (self.inputs & !self.outputs) & (1 << id) != 0
                } else {
                    regs[id] != u8::MAX
                }
            };
            if last[N + i] == 0 || !stable(a) || !stable(b) {
                continue;
            }
            let mut free = (0..N).filter(|&r| self.inputs & (1 << r) == 0 && free_at[r] == 0);
            let Some(r) = free.nth(2) else { break };
            binary(w, op, r as u8, regs[a], regs[b])?;
            last[N + i] = end;
            free_at[r] = end;
            regs[N + i] = r as u8;
        }
        let head = w.0.len();
        for (i, node) in self.nodes.iter().enumerate() {
            let id = N + i;
            if last[id] == 0 {
                continue;
            }
            if regs[id] != u8::MAX {
                continue;
            }
            if let Expr::Store(view, src) = *node {
                let Kind::Scratch(format) = arrays[view as usize].1 else {
                    return None;
                };
                w.store_element(format, regs[src], VIEW_BASE[view as usize], fail)?;
                continue;
            }
            if matches!(node, Expr::Property) {
                regs[id] = 14;
                continue;
            }
            let reuse = if let Expr::Binary(_, a, _) | Expr::Extremum(_, a, _) = *node
                && last[a] == id
                && regs[a] != 14
                && (a >= N
                    || self.exits.iter().all(|exit| match exit {
                        Exit::Test(..) => true,
                        Exit::Leaf(copies) => copies.contains(&(a as u8, id)),
                    })) {
                Some(regs[a])
            } else {
                None
            };
            let d = reuse.or_else(|| {
                (0..N as u8).find(|&r| self.inputs & (1 << r) == 0 && free_at[r as usize] < id)
            })?;
            free_at[d as usize] = last[id];
            match *node {
                Expr::Induction => {
                    w.xmm(0x66, 0x57, d, d);
                    w.xmm(0xf2, 0x2a, d, 0);
                }
                Expr::Constant(_)
                | Expr::Field(_)
                | Expr::First(_)
                | Expr::Store(..)
                | Expr::Property => unreachable!(),
                Expr::Element(v, _) => {
                    let base = VIEW_BASE[v as usize];
                    let kind = match arrays[v as usize].1 {
                        Kind::Scratch(format) => typed_kind(format)?,
                        kind => kind,
                    };
                    // Keep EAX live as the address index. The general
                    // narrow load helper would overwrite it.
                    match kind {
                        Kind::F32 | Kind::F64 | Kind::I32 | Kind::Records(_) | Kind::Column(_) => {
                            // CVTSS2SD and CVTSI2SD merge the upper lane.
                            // Avoid a loop-carried dependency on a recycled XMM.
                            if matches!(kind, Kind::F32 | Kind::I32) {
                                w.xmm(0x66, 0x57, d, d);
                            }
                            w.load_element(kind, d, base);
                        }
                        Kind::U32 => {
                            w.rex(8, base);
                            w.0.extend([0x8b, 0x04, 0x80 | (base & 7)]); // mov r8d,[base+rax*4]
                            w.xmm(0x66, 0x57, d, d);
                            w.0.extend([
                                0xf2,
                                0x49 | ((d >> 3) << 2),
                                0x0f,
                                0x2a,
                                0xc0 | ((d & 7) << 3),
                            ]);
                        }
                        Kind::Scratch(_) => return None,
                        _ => {
                            let (opcode, scale) = match kind {
                                Kind::Latin1 | Kind::U8 => (0xb6, 0),
                                Kind::Utf16 | Kind::U16 => (0xb7, 0x40),
                                Kind::I8 => (0xbe, 0),
                                Kind::I16 => (0xbf, 0x40),
                                _ => return None,
                            };
                            w.rex(8, base);
                            w.0.extend([0x0f, opcode, 0x04, scale | (base & 7)]);
                            w.xmm(0x66, 0x57, d, d);
                            w.xmm(0xf2, 0x2a, d, 8);
                        }
                    }
                }
                Expr::Unary(Unary::Abs, src) => {
                    w.copy_number(d, 14);
                    w.xmm(0x66, 0x55, d, regs[src]);
                }
                Expr::Unary(op, src) => w.unary_number(op, d, regs[src], fail),
                Expr::Shift(kind, value) => {
                    // EAX holds the exact linear index. R8D is scratch and
                    // a 32-bit BMI2 write always clears its upper half.
                    let src = if let Some(bits) = value {
                        w.0.extend([0x41, 0xb8]); // mov r8d, imm32
                        w.0.extend(bits.to_le_bytes());
                        8
                    } else {
                        0
                    };
                    if !w.bmi_shift(kind, 8, src, 0) {
                        return None;
                    }
                    w.xmm(0x66, 0x57, d, d);
                    if kind == O::UnsignedShiftRight {
                        w.unsigned_to_number(d, 8);
                    } else {
                        w.xmm(0xf2, 0x2a, d, 8);
                    }
                }
                Expr::Imul(a, k) => {
                    // EAX, ECX and EDX carry loop state. R8 is scratch.
                    w.truncate_word(8, regs[a], fail);
                    w.0.extend([0x45, 0x69, 0xc0]); // imul r8d,r8d,imm32
                    w.0.extend(k.to_le_bytes());
                    w.xmm(0x66, 0x57, d, d);
                    w.xmm(0xf2, 0x2a, d, 8);
                }
                Expr::Extremum(min, a, b) => w.extremum(min, d, regs[a], regs[b]),
                Expr::Binary(op, a, b) => binary(w, op, d, regs[a], regs[b])?,
            }
            regs[id] = d;
        }
        if let Some(value) = self.property {
            // XMM14 carries the property across iterations until the poll.
            if regs[value] != 14 {
                // A VM slot can retain the pre-store property (e.g. x=o.x++).
                // Save the old value before replacing the accumulator.
                if let Some(i) = self.nodes.iter().position(|n| *n == Expr::Property)
                    && last[N + i] == end
                {
                    w.copy_number(15, 14);
                    regs[N + i] = 15;
                }
                w.copy_number(14, regs[value]);
            }
        }
        let mut pending = vec![None; self.exits.len()];
        let mut joins = Vec::new();
        for (i, exit) in self.exits.iter().enumerate() {
            if let Some(at) = pending[i] {
                w.bind(at, w.0.len());
            }
            match *exit {
                Exit::Test(test, target) => {
                    w.xmm(0x66, 0x2e, regs[test.lhs], regs[test.rhs]);
                    pending[target] = Some(w.jcc(test.otherwise));
                }
                Exit::Leaf(ref copies) => {
                    for &(dst, src) in copies {
                        // An old accumulator used by a different destination
                        // needs a parallel copy. Leave this case checked.
                        if src < N && src != dst as usize && self.outputs & (1 << src) != 0 {
                            return None;
                        }
                        if self.partial & (1 << dst) != 0 && src != dst as usize {
                            w.number_tag(dst, 0);
                        }
                        if dst != regs[src] {
                            w.copy_number(dst, regs[src]);
                        }
                    }
                    if i + 1 < self.exits.len() {
                        joins.push(w.jump());
                    }
                }
            }
        }
        for at in joins {
            w.bind(at, w.0.len());
        }
        Some(head)
    }

    // For an exact signed i32 accumulator and an invariant i32 addend,
    // every intermediate integer in a batch fits in 48 magnitude bits.
    // A single multiply and add give the same result, including signed
    // zeros. Fractional, nonfinite and large inputs keep the serial loop.
    fn scaled_add(&self, w: &mut Writer) -> Option<usize> {
        const { assert!(crate::vm::jit::lowering::LIMIT <= 65_536) }
        if self.address.is_some() || self.property.is_some() {
            return None;
        }
        let [Exit::Leaf(copies)] = self.exits.as_slice() else {
            return None;
        };
        let &[(dst, a)] = copies.as_slice() else {
            return None;
        };
        let Expr::Binary(op @ (O::Add | O::Sub), left, right) =
            *self.nodes.get(a.checked_sub(N)?)?
        else {
            return None;
        };
        if left != dst as usize || left == right {
            return None;
        }
        let increment = if right < N {
            right as u8
        } else {
            match self.nodes[right - N] {
                Expr::Field(f) => w.scalar(0x10, 14, offset_of!(Frame, fields) + 8 * f as usize),
                Expr::Constant(bits) => {
                    w.mov(8, 0);
                    w.literal(14, bits);
                    w.mov(0, 8);
                }
                _ => return None,
            }
            14
        };
        let mut serial = Vec::new();
        for r in [dst, increment] {
            w.xmm(0xf2, 0x2c, 8, r);
            w.xmm(0xf2, 0x2a, 15, 8);
            w.xmm(0x66, 0x2e, 15, r);
            serial.push(w.jcc(0x8a));
            serial.push(w.jcc(0x85));
        }
        w.xmm(0xf2, 0x2a, 15, 1);
        w.xmm(0xf2, 0x59, 15, increment);
        w.xmm(0xf2, if op == O::Add { 0x58 } else { 0x5c }, dst, 15);
        w.mov(0, 2);
        let finished = w.jump();
        for j in serial {
            w.bind(j, w.0.len());
        }
        Some(finished)
    }

    fn emit(&self, arrays: &[(u8, Kind)]) -> Option<Writer> {
        let mut w = Writer::default();
        let mut skip = Vec::new();
        let mut fail = Vec::new();
        let value = |slot: u8| offset_of!(Frame, values) + 8 * slot as usize;
        for r in 0..N as u8 {
            if self.partial & (1 << r) != 0 {
                w.scalar(0x10, r, value(r));
            } else if self.inputs & (1 << r) != 0 || r == self.index {
                w.0.extend([0x80, 0xbf]);
                w.0.extend(((offset_of!(Frame, tags) + r as usize) as u32).to_le_bytes());
                w.0.push(0);
                skip.push(w.jcc(0x85));
                w.scalar(0x10, r, value(r));
            }
        }
        if self.nodes.contains(&Expr::Property) {
            w.scalar(0x10, 14, offset_of!(Frame, property));
        } else if self
            .nodes
            .iter()
            .any(|n| matches!(n, Expr::Unary(Unary::Abs, _)))
        {
            w.literal(14, (-0.0f64).to_bits());
        }
        // EAX = previous i, exact and nonnegative. All failed guards
        // fall through to the checked kernel with ECX=0 and frame intact.
        w.xmm(0xf2, 0x2c, 0, self.index);
        w.0.extend([0x85, 0xc0]);
        skip.push(w.jcc(0x88));
        w.xmm(0xf2, 0x2a, 15, 0);
        w.xmm(0x66, 0x2e, 15, self.index);
        skip.push(w.jcc(0x8a));
        skip.push(w.jcc(0x85));
        // EDX = exact, nonnegative JS bound. It may come from another
        // array or an ordinary property. Guard every live view separately.
        let bound = match self.bound {
            Bound::Literal(n) => {
                w.0.push(0xba); // mov edx, n
                w.0.extend(n.to_le_bytes());
                None
            }
            Bound::Field(f) => Some(offset_of!(Frame, fields) + 8 * f),
            Bound::Slot(s) => {
                w.0.extend([0x80, 0xbf]);
                w.0.extend(((offset_of!(Frame, tags) + s) as u32).to_le_bytes());
                w.0.push(0);
                skip.push(w.jcc(0x85));
                Some(value(s as u8))
            }
        };
        if let Some(offset) = bound {
            w.scalar(0x10, self.index, offset);
            w.xmm(0xf2, 0x2c, 2, self.index);
            w.0.extend([0x85, 0xd2]);
            skip.push(w.jcc(0x88));
            w.xmm(0xf2, 0x2a, 15, 2);
            w.xmm(0x66, 0x2e, 15, self.index);
            skip.push(w.jcc(0x8a));
            skip.push(w.jcc(0x85));
        }
        // For a cyclic index the divisor bounds every address. Mixed
        // direct/cyclic loops stay on the checked path.
        if let Some(Address::Cyclic(n)) = self.address {
            w.0.extend([0x41, 0xb8]);
            w.0.extend(n.to_le_bytes());
        }
        for (v, &base) in VIEW_BASE[..arrays.len()].iter().enumerate() {
            let view = offset_of!(Frame, views) + size_of::<View>() * v;
            if matches!(self.address, Some(Address::Cyclic(_))) {
                w.0.extend([0x4c, 0x3b, 0x87]); // cmp r8,[view.len]
            } else {
                w.0.extend([0x48, 0x3b, 0x97]); // cmp rdx,[view.len]
            }
            w.0.extend(((view + offset_of!(View, len)) as u32).to_le_bytes());
            skip.push(w.jcc(0x87));
            w.0.extend([0x48 | ((base >> 3) << 2), 0x8b, 0x87 | ((base & 7) << 3)]);
            w.0.extend(((view + offset_of!(View, data)) as u32).to_le_bytes());
        }
        // prefix = min(len - i - 1, limit) - 1. Use signed comparisons
        // until a positive prefix is proven. No arithmetic can wrap here.
        w.0.extend([0x29, 0xc2, 0xff, 0xca]); // sub edx,eax; dec edx
        let limit = (offset_of!(Frame, limit) as u32).to_le_bytes();
        w.0.extend([0x3b, 0x97]);
        w.0.extend(limit);
        w.0.extend([0x0f, 0x4f, 0x97]); // cmovg edx,[limit]
        w.0.extend(limit);
        w.0.extend([0x83, 0xfa, 1]);
        skip.push(w.jcc(0x8e));
        w.0.extend([0xff, 0xca, 0x89, 0xd1]); // dec edx; mov ecx,edx
        w.0.extend([0xff, 0xc0, 0x01, 0xc2]); // inc eax; add edx,eax
        if let Some(Address::Cyclic(n)) = self.address {
            // All guards passed. Save the exact last index before reusing
            // EAX for the wrapped address and EDX for the countdown.
            w.0.extend([0xff, 0xca]); // dec edx
            w.xmm(0xf2, 0x2a, self.index, 2);
            w.scalar(0x11, self.index, value(self.index));
            if (n as u32).is_power_of_two() {
                w.0.push(0x25);
                w.0.extend((n - 1).to_le_bytes());
            } else {
                w.0.extend([0x31, 0xd2, 0x41, 0xf7, 0xf0]); // xor edx,edx; div r8d
                w.mov(0, 2);
            }
            w.mov(2, 1);
            let head = self.body(&mut w, arrays, &mut fail)?;
            w.0.extend([0xff, 0xc0]); // inc eax
            if (n as u32).is_power_of_two() {
                w.0.push(0x25);
                w.0.extend((n - 1).to_le_bytes());
            } else {
                w.0.push(0x3d);
                w.0.extend(n.to_le_bytes());
                w.0.extend([0x75, 0x02, 0x31, 0xc0]); // jne +2; xor eax,eax
            }
            w.0.extend([0xff, 0xca]); // dec edx
            w.backedge(0x85, head);
        } else {
            // A write-only private field is observed only at the batch
            // boundary. Evaluate just the last assignment of the prefix.
            if self.property.is_some() && self.outputs == 0 && !self.nodes.contains(&Expr::Property)
            {
                w.mov(0, 2);
                w.0.extend([0xff, 0xc8]);
            }
            let scaled = self.scaled_add(&mut w);
            let head = self.body(&mut w, arrays, &mut fail)?;
            w.0.extend([0xff, 0xc0, 0x39, 0xd0]); // inc eax; cmp eax,edx
            w.backedge(0x82, head);
            if let Some(at) = scaled {
                w.bind(at, w.0.len());
            }
            w.0.extend([0xff, 0xc8]); // restore the last completed index
            w.xmm(0xf2, 0x2a, self.index, 0);
            w.scalar(0x11, self.index, value(self.index));
        }
        if self.property.is_some() {
            w.scalar(0x11, 14, offset_of!(Frame, property));
        }
        for slot in 0..N as u8 {
            if self.outputs & (1 << slot) != 0 {
                w.scalar(0x11, slot, value(slot));
            }
        }
        if !fail.is_empty() {
            // Integer conversion failed at EAX, before the store. Scratch
            // will be discarded and only the completed prefix replayed.
            let done = w.jump();
            for j in fail {
                w.bind(j, w.0.len());
            }
            w.scalar(0x10, 15, value(self.index));
            w.xmm(0xf2, 0x2c, 2, 15);
            w.rr(0x29, 0, 2);
            w.0.extend([0xf7, 0xd8, 0xc3]); // -(current - previous) == !completed
            w.bind(done, w.0.len());
        }
        for j in skip {
            w.bind(j, w.0.len());
        }
        Some(w)
    }
}

pub(super) fn prefix(kernel: Kernel<'_>) -> Option<Writer> {
    Reduction::read(kernel)?.emit(kernel.arrays)
}

#[test]
fn reduction_prefix_matches_checked_frame_at_exits_and_polls() {
    use crate::vm::jit::compiler::{number::Checks, snakedance};
    let arrays = [
        (3, Kind::F64),
        (5, Kind::F32),
        (6, Kind::I32),
        (7, Kind::F64),
    ];
    let ops = [
        Inst::CopyPrimitive(0, 1),
        Inst::Math(O::Inc, 2, 0, 0),
        Inst::CopyPrimitive(1, 2),
        Inst::Move(2, 3),
        Inst::Field(0, 0),
        Inst::Unless(0, 1, false, usize::MAX),
        Inst::Index(2, 0, 1),
        Inst::Compare(O::GreaterThan, 0, 2, 4),
        Inst::Truth(0, false, 15),
        Inst::Index(2, 1, 1),
        Inst::Index(0, 2, 1),
        Inst::Math(O::Add, 2, 2, 0),
        Inst::Index(0, 3, 1),
        Inst::Math(O::Mul, 2, 2, 0),
        Inst::CopyPrimitive(4, 2),
    ];
    let checks = ops.map(|op| Checks::new(op, 0xe8, 255, &arrays));
    let kernel = Kernel {
        word: None,
        facts: &crate::vm::jit::compiler::number::optimize::LoopFacts::from_ops(
            &ops,
            8,
            0xe8,
            arrays.len(),
        ),
        slots: 8,
        width: 8,
        roots: 0xe8,
        arrays: &arrays,
        ops: &ops,
        checks: &checks,
    };
    let graph = Reduction::read(kernel).unwrap();
    assert_eq!(graph.nodes.len(), 6);
    assert!(prefix(kernel).is_some());
    let slow = snakedance::number::compile(kernel)
        .unwrap()
        .install()
        .unwrap();
    let fast = super::compile(kernel).unwrap().install().unwrap();
    let data = [-0., 0., -3., f64::NAN, 4., 3., -1., 8., -1., 10.];
    let floats = [1.5f32; 10];
    let ints = [1i32; 9];
    for start in [
        -1.,
        -0.,
        1.,
        5.,
        8.,
        9.,
        10.,
        0.5,
        f64::NAN,
        f64::INFINITY,
        2_147_483_647.,
    ] {
        for limit in [1, 2, 3, 7, 9, 10, 65_536] {
            for bound in [4., 4.5, 9., 10., 11., f64::NAN, f64::INFINITY] {
                for tag in [0, crate::vm::jit::compiler::number::BOOLEAN] {
                    let mut frame = Frame {
                        limit,
                        ..Frame::default()
                    };
                    frame.views[0] = View {
                        data: data.as_ptr().cast(),
                        len: data.len() as u64,
                    };
                    frame.views[1] = View {
                        data: floats.as_ptr().cast(),
                        len: floats.len() as u64,
                    };
                    frame.views[2] = View {
                        data: ints.as_ptr().cast(),
                        len: ints.len() as u64,
                    };
                    frame.views[3] = frame.views[0];
                    frame.fields[0] = bound;
                    frame.values[1] = start;
                    frame.values[4] = -0.;
                    frame.tags[3] = 4;
                    frame.tags[4] = tag;
                    let mut other = Frame { ..frame };
                    // SAFETY: Both images use the private Number ABI. The
                    // checked and optimized views borrow the same live data.
                    let run = |page: &[u8], f: &mut Frame| unsafe {
                        std::mem::transmute::<*const u8, unsafe extern "C" fn(*mut Frame) -> i32>(
                            page.as_ptr(),
                        )(f)
                    };
                    let n = run(&slow, &mut frame);
                    assert_eq!(n, run(&fast, &mut other));
                    if n >= 0 {
                        assert_eq!(frame.tags, other.tags);
                        assert_eq!(
                            frame.values.map(f64::to_bits),
                            other.values.map(f64::to_bits)
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn compact_loop_header_accepts_code_units_and_initialized_inline_slots() {
    use crate::vm::jit::compiler::number::Checks;
    let accepts = |kind, body: &[Inst]| {
        let arrays = [(3, kind)];
        let mut ops = vec![
            Inst::Math(O::Inc, 1, 1, 1),
            Inst::Move(2, 3),
            Inst::Field(0, 0),
            Inst::Unless(0, 1, false, usize::MAX),
            Inst::Index(2, 0, 1),
        ];
        ops.extend_from_slice(body);
        let checks: Vec<_> = ops
            .iter()
            .map(|&op| Checks::new(op, 8, 31, &arrays))
            .collect();
        prefix(Kernel {
            word: None,
            facts: &crate::vm::jit::compiler::number::optimize::LoopFacts::from_ops(
                &ops,
                5,
                8,
                arrays.len(),
            ),
            slots: 5,
            width: 6,
            roots: 8,
            arrays: &arrays,
            ops: &ops,
            checks: &checks,
        })
        .is_some()
    };
    let count = [
        Inst::Unit(0, 120),
        Inst::CompareUnits(O::StrictEq, 0, 2, 0),
        Inst::Truth(0, false, 9),
        Inst::Math(O::Inc, 4, 4, 4),
    ];
    assert!(accepts(Kind::Latin1, &count));
    assert!(accepts(Kind::Utf16, &count));
    assert!(!accepts(Kind::F64, &count));
    let sum = [Inst::Math(O::Pos, 5, 2, 2), Inst::Math(O::Add, 4, 4, 5)];
    assert!(accepts(Kind::F64, &sum));
    assert!(!accepts(Kind::F64, &sum[1..]));
}

#[cfg(test)]
mod tests {
    use super::{Binary, Frame, Inst, Kernel, Kind, O, Reduction, View, prefix};
    use crate::vm::jit::compiler::{
        number::{BOOLEAN, Checks},
        snakedance,
    };

    const STEP: Inst = Inst::Math(O::Inc, 0, 0, 0);
    const EXIT: Inst = Inst::Unless(1, 0, false, usize::MAX);

    fn with_kernel(ops: &[Inst], arrays: &[(u8, Kind)], test: impl FnOnce(Kernel<'_>)) {
        let roots = if arrays.is_empty() { 0 } else { 1 << 6 };
        let checks: Vec<_> = ops
            .iter()
            .map(|&op| Checks::new(op, roots, 127, arrays))
            .collect();
        test(Kernel {
            word: None,
            facts: &crate::vm::jit::compiler::number::optimize::LoopFacts::from_ops(
                ops,
                7,
                roots,
                arrays.len(),
            ),
            slots: 7,
            width: 7,
            roots,
            ops,
            arrays,
            checks: &checks,
        });
    }

    fn compare(kernel: Kernel<'_>) -> impl Fn(Frame) {
        assert!(prefix(kernel).is_some());
        let slow = snakedance::number::compile(kernel)
            .unwrap()
            .install()
            .unwrap();
        let fast = super::super::compile(kernel).unwrap().install().unwrap();
        move |mut frame| {
            let mut other = Frame { ..frame };
            let mut before = [1f64.to_bits(); 16];
            let mut after = before;
            for (v, (_, kind)) in kernel.arrays.iter().enumerate() {
                if matches!(kind, Kind::Scratch(_)) {
                    assert!(frame.scratch.len <= 16);
                    frame.views[v] = View {
                        data: before.as_mut_ptr().cast(),
                        len: frame.scratch.len,
                    };
                    other.views[v] = View {
                        data: after.as_mut_ptr().cast(),
                        len: frame.scratch.len,
                    };
                }
            }
            // SAFETY: The two installed images use the private Number ABI.
            // All tests below keep the backing slices live through both calls.
            let run = |page: &[u8], f: &mut Frame| unsafe {
                std::mem::transmute::<*const u8, unsafe extern "C" fn(*mut Frame) -> i32>(
                    page.as_ptr(),
                )(f)
            };
            let count = run(&slow, &mut frame);
            assert_eq!(count, run(&fast, &mut other));
            assert_eq!(before, after);
            if count >= 0 {
                assert_eq!(frame.tags, other.tags);
                assert_eq!(frame.last, other.last);
                assert_eq!(frame.property.to_bits(), other.property.to_bits());
                assert_eq!(
                    frame.values.map(f64::to_bits),
                    other.values.map(f64::to_bits)
                );
            }
        }
    }

    #[test]
    fn induction_shifts_preserve_counts_and_frame_across_word_boundaries() {
        use crate::vm::jit::compiler::x64::isa;
        for op in [O::ShiftLeft, O::ShiftRight, O::UnsignedShiftRight] {
            for src in [0, 3] {
                let ops = [
                    STEP,
                    EXIT,
                    Inst::Set(3, (-4_294_967_313.5f64).to_bits()),
                    Inst::Math(op, 4, src, 0),
                    Inst::Math(O::Add, 5, 5, 4),
                ];
                with_kernel(&ops, &[], |kernel| {
                    if isa::host() & isa::BMI2 == 0 {
                        assert!(prefix(kernel).is_none());
                        return;
                    }
                    assert_ne!(prefix(kernel).unwrap().finish().1 & isa::BMI2, 0);
                    let run = compare(kernel);
                    for start in [-1., 0., 0.5, 30., 31., 62., 2_147_483_610.] {
                        for limit in [1, 2, 33, 65, 257] {
                            let mut f = Frame {
                                limit,
                                ..Frame::default()
                            };
                            f.values[0] = start;
                            f.values[1] = (start + 130.).min(f64::from(i32::MAX));
                            f.values[5] = 0.125;
                            run(f);
                        }
                    }
                });
            }
        }
        // A cyclic address wraps EAX. It cannot double as the linear count.
        let ops = [
            STEP,
            EXIT,
            Inst::Rem(2, 0, 3),
            Inst::Index(3, 0, 2),
            Inst::Math(O::ShiftLeft, 4, 0, 0),
            Inst::Math(O::Add, 5, 5, 4),
        ];
        with_kernel(&ops, &[(6, Kind::F64)], |k| {
            assert!(Reduction::read(k).is_none());
        });
    }

    #[test]
    fn immediate_imul_keeps_index_and_replays_at_the_first_bad_conversion() {
        for (a, b) in [(3, 4), (4, 3)] {
            let ops = [
                STEP,
                EXIT,
                Inst::Index(3, 0, 0),
                Inst::Set(4, 2_654_435_761.75f64.to_bits()),
                Inst::Binary(Binary::Imul, 4, a, b),
                Inst::Math(O::Add, 5, 5, 4),
            ];
            with_kernel(&ops, &[(6, Kind::F64)], |kernel| {
                let run = compare(kernel);
                for x in [-1.5, 4_294_967_295., f64::NAN, f64::INFINITY, 1e90] {
                    let data = [0., 3., -4., x, -0., 2., 7., 0.];
                    for limit in [2, 4, 6, 16] {
                        let mut f = Frame {
                            limit,
                            ..Frame::default()
                        };
                        f.tags[6] = 7;
                        f.values[1] = data.len() as f64;
                        f.views[0] = View {
                            data: data.as_ptr().cast(),
                            len: data.len() as u64,
                        };
                        run(f);
                    }
                }
            });
        }
    }

    #[test]
    fn extrema_match_checked_kernel_including_signed_zero_and_nan() {
        for op in [Binary::Min, Binary::Max] {
            let ops = [
                STEP,
                EXIT,
                Inst::Binary(op, 4, 2, 3),
                Inst::Math(O::Mul, 5, 5, 4),
            ];
            with_kernel(&ops, &[], |kernel| {
                let run = compare(kernel);
                for (x, y) in [
                    (0., -0.),
                    (-0., 0.),
                    (f64::NAN, 1.),
                    (3., f64::NAN),
                    (-1., 2.),
                    (2., -1.),
                ] {
                    for limit in [1, 2, 37, 129] {
                        let mut f = Frame {
                            limit,
                            ..Frame::default()
                        };
                        f.values[..6].copy_from_slice(&[0., 100., x, y, 0., 1.]);
                        run(f);
                    }
                }
            });
        }
    }

    #[test]
    fn invariant_arithmetic_precedes_the_loop_but_accumulation_stays_ordered() {
        let ops = [
            STEP,
            EXIT,
            Inst::Math(O::Mul, 4, 2, 3),
            Inst::Math(O::Add, 5, 5, 4),
        ];
        with_kernel(&ops, &[], |kernel| {
            let graph = Reduction::read(kernel).unwrap();
            let mut w = super::Writer::default();
            let head = graph.body(&mut w, &[], &mut Vec::new()).unwrap();
            let has_scalar = |bytes: &[u8], op| {
                bytes.windows(4).any(|v| {
                    v[2] == op && v[3] >= 0xc0 && (v[1] == 0x0f || (v[0] == 0xc5 && v[1] & 7 == 3))
                }) || bytes.windows(5).any(|v| {
                    v[0] == 0xc4 && v[1] & 31 == 1 && v[2] & 7 == 3 && v[3] == op && v[4] >= 0xc0
                })
            };
            assert!(has_scalar(&w.0[..head], 0x59));
            assert!(!has_scalar(&w.0[head..], 0x59));
            assert!(has_scalar(&w.0[head..], 0x58));
            let run = compare(kernel);
            for scale in [0., -0., 0.1, f64::INFINITY, f64::NAN] {
                for limit in [1, 2, 37, 129] {
                    let mut f = Frame {
                        limit,
                        ..Frame::default()
                    };
                    f.values[..6].copy_from_slice(&[0., 100., scale, 1.25, 0., 0.5]);
                    run(f);
                }
            }
        });
    }

    #[test]
    fn cyclic_loads_and_short_views_match_checked_kernel() {
        let data = [0x807f_80ff_u32, 0xffff_ffff, 0x8000_0000, 0, 17];
        for kind in [
            Kind::I8,
            Kind::U8,
            Kind::I16,
            Kind::U16,
            Kind::I32,
            Kind::U32,
        ] {
            for divisor in [1, 4, 5] {
                let ops = [
                    STEP,
                    EXIT,
                    Inst::Rem(3, 0, divisor),
                    Inst::Index(4, 0, 3),
                    Inst::Math(O::Add, 2, 2, 4),
                ];
                with_kernel(&ops, &[(6, kind)], |kernel| {
                    let check = compare(kernel);
                    for len in [0, 3, 5] {
                        for start in [-1., 0., 3., 7.5, 2_147_483_630.] {
                            for limit in [1, 2, 3, 17, 65_536] {
                                let mut frame = Frame {
                                    limit,
                                    ..Frame::default()
                                };
                                frame.views[0] = View {
                                    data: data.as_ptr().cast(),
                                    len,
                                };
                                frame.tags[6] = 7;
                                frame.values[0] = start;
                                frame.values[1] = 2_147_483_647.;
                                check(frame);
                            }
                        }
                    }
                });
            }
        }
    }

    #[test]
    fn scaled_add_keeps_exact_integer_and_serial_float_semantics() {
        for op in [O::Add, O::Sub] {
            let ops = [STEP, EXIT, Inst::Field(3, 0), Inst::Math(op, 2, 2, 3)];
            with_kernel(&ops, &[], |kernel| {
                let check = compare(kernel);
                for (acc, step) in [
                    (-0., -0.),
                    (0., -0.),
                    (-0., 0.),
                    (-7., 1.),
                    (2_147_483_647., -2_147_483_648.),
                    (0., 0.1),
                    (0.1, 1.),
                    (1e20, 1.),
                    (f64::NAN, 3.),
                    (1., f64::INFINITY),
                ] {
                    for bound in [0., 5., 9.5, 70_000., f64::NAN, f64::INFINITY] {
                        for limit in [1, 2, 9, 65_536] {
                            for tag in [0, BOOLEAN] {
                                let mut frame = Frame {
                                    limit,
                                    ..Frame::default()
                                };
                                frame.tags[1] = tag;
                                frame.values[1] = bound;
                                frame.values[2] = acc;
                                frame.fields[0] = step;
                                check(frame);
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn literal_bound_and_numeric_index_match_at_polls() {
        let ops = [
            STEP,
            Inst::Set(1, 23f64.to_bits()),
            EXIT,
            Inst::Math(O::Div, 3, 4, 0),
            Inst::Math(O::Add, 2, 2, 3),
        ];
        with_kernel(&ops, &[], |kernel| {
            let check = compare(kernel);
            for limit in [1, 2, 18, 22, 65_536] {
                let mut frame = Frame {
                    limit,
                    ..Frame::default()
                };
                frame.values[4] = 7.;
                check(frame);
            }
        });
    }

    #[test]
    fn negation_matches_js_for_nan_and_both_zeros() {
        let data = [1., -0., f64::NAN, 0., -1., f64::INFINITY];
        let ops = [
            STEP,
            EXIT,
            Inst::Index(3, 0, 0),
            Inst::Not(3, 3),
            Inst::Truth(3, false, 6),
            Inst::Math(O::Inc, 2, 2, 2),
        ];
        with_kernel(&ops, &[(6, Kind::F64)], |kernel| {
            let check = compare(kernel);
            for limit in 1..=7 {
                let mut frame = Frame {
                    limit,
                    ..Frame::default()
                };
                frame.values[1] = 6.;
                frame.views[0] = View {
                    data: data.as_ptr().cast(),
                    len: 6,
                };
                frame.tags[6] = 7;
                check(frame);
            }
        });
    }

    #[test]
    fn first_code_unit_uses_the_current_view_after_guards() {
        let ops = [
            STEP,
            EXIT,
            Inst::Index(3, 0, 0),
            Inst::Set(4, 0),
            Inst::Index(4, 0, 4),
            Inst::CompareUnits(O::StrictEq, 5, 3, 4),
            Inst::Truth(5, false, 8),
            Inst::Math(O::Inc, 2, 2, 2),
        ];
        for kind in [Kind::Utf16, Kind::Latin1] {
            with_kernel(&ops, &[(6, kind)], |kernel| {
                let check = compare(kernel);
                for data in [[0x1234_u16, 0x1234, 0x0034, 0x1234], [0, 1, 2, 3]] {
                    for len in [0, 2, 4] {
                        for limit in [2, 3, 4] {
                            let mut frame = Frame {
                                limit,
                                ..Frame::default()
                            };
                            frame.values[1] = 4.;
                            frame.views[0] = View {
                                data: data.as_ptr().cast(),
                                len,
                            };
                            frame.tags[6] = 7;
                            check(frame);
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn scratch_stores_round_before_readback_and_replay_only_completed_work() {
        use crate::builtins::typed_array::TypedArrayKind as T;
        // Read through both aliases on either side of a store. Reusing a
        // pre-store load or forwarding an unrounded value changes the sum.
        let ops = [
            STEP,
            EXIT,
            Inst::Index(3, 0, 0),
            Inst::Math(O::Add, 2, 2, 3),
            Inst::Index(4, 1, 0),
            Inst::StoreIndex(4, 2, 0),
            Inst::Index(3, 0, 0),
            Inst::Math(O::Add, 2, 2, 3),
        ];
        for format in [
            T::Float64,
            T::Float32,
            T::Int8,
            T::Uint8Clamped,
            T::Uint8,
            T::Int16,
            T::Uint16,
            T::Int32,
            T::Uint32,
        ] {
            let arrays = [
                (6, Kind::Scratch(format)),
                (6, Kind::F64),
                (6, Kind::Scratch(format)),
            ];
            with_kernel(&ops, &arrays, |kernel| {
                let check = compare(kernel);
                for special in [f64::INFINITY, f64::NAN, 1e25, -0., 1.25] {
                    let data = [0., 1.1, -1., 2.5, 3.5, 258., special, 2., 1.];
                    for len in [0, 5, 9] {
                        for limit in [1, 2, 5, 7, 8, 65_536] {
                            let mut frame = Frame {
                                limit,
                                ..Frame::default()
                            };
                            frame.values[1] = 9.;
                            frame.scratch.len = len;
                            frame.views[1] = View {
                                data: data.as_ptr().cast(),
                                len: 9,
                            };
                            frame.tags[6] = 7;
                            check(frame);
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn field_accumulator_and_last_write_preserve_poll_state() {
        for ops in [
            vec![STEP, EXIT, Inst::Math(O::Mul, 3, 0, 2), Inst::StoreField(3)],
            vec![
                STEP,
                EXIT,
                Inst::ReadBack(3),
                Inst::Math(O::Add, 3, 3, 2),
                Inst::StoreField(3),
                Inst::ReadBack(4),
            ],
            vec![
                STEP,
                EXIT,
                Inst::ReadBack(3),
                Inst::Math(O::Add, 4, 3, 2),
                Inst::StoreField(4),
                Inst::Move(2, 3),
            ],
        ] {
            with_kernel(&ops, &[], |kernel| {
                let check = compare(kernel);
                for step in [0.1, -0., 1., f64::INFINITY] {
                    for limit in [1, 2, 3, 15, 65_536] {
                        let mut frame = Frame {
                            limit,
                            property: -0.,
                            ..Frame::default()
                        };
                        frame.values[1] = 512.;
                        frame.values[2] = step;
                        check(frame);
                    }
                }
            });
        }
    }

    #[test]
    fn repeated_diamonds_preserve_partial_values_and_tags() {
        // r5 may still be nonnumeric when the first arm is skipped.
        let ops = [
            STEP,
            EXIT,
            Inst::Index(3, 0, 0),
            Inst::Unless(3, 4, false, 6),
            Inst::Set(5, 3f64.to_bits()),
            Inst::Math(O::Add, 2, 2, 5),
            Inst::Unless(4, 3, false, 8),
            Inst::Math(O::Sub, 2, 2, 3),
        ];
        with_kernel(&ops, &[(6, Kind::F64)], |kernel| {
            let check = compare(kernel);
            let data = [0., -1., f64::NAN, 3., -0., 4., -2., 0.];
            for start in [0., 1., 2., 4.] {
                for limit in 1..=9 {
                    let mut frame = Frame {
                        limit,
                        ..Frame::default()
                    };
                    frame.values[0] = start;
                    frame.values[1] = 8.;
                    frame.tags[5] = BOOLEAN;
                    frame.tags[6] = 7;
                    frame.views[0] = View {
                        data: data.as_ptr().cast(),
                        len: 8,
                    };
                    check(frame);
                }
            }
        });
    }

    #[test]
    fn bounded_paths_reject_conditional_writes_and_excessive_expansion() {
        let mut ops = vec![
            STEP,
            EXIT,
            Inst::Unless(2, 3, false, 4),
            Inst::StoreField(2),
        ];
        with_kernel(&ops, &[], |kernel| assert!(prefix(kernel).is_none()));
        ops.truncate(2);
        for _ in 0..4 {
            ops.push(Inst::Unless(2, 3, false, ops.len() + 2));
            ops.push(Inst::Math(O::Inc, 2, 2, 2));
        }
        with_kernel(&ops, &[], |kernel| assert!(prefix(kernel).is_none()));
    }

    #[test]
    fn reject_mutable_bounds_stores_and_mixed_addresses() {
        let base = [
            STEP,
            EXIT,
            Inst::Rem(3, 0, 5),
            Inst::Index(4, 0, 3),
            Inst::Math(O::Add, 2, 2, 4),
        ];
        for extra in [
            Inst::Move(1, 2),
            Inst::StoreField(2),
            Inst::Index(5, 0, 0),
            Inst::Math(O::Add, 2, 2, 0),
        ] {
            let mut ops = base.to_vec();
            ops.push(extra);
            with_kernel(&ops, &[(6, Kind::F64)], |kernel| {
                assert!(Reduction::read(kernel).is_none());
            });
        }
    }
}
