//! Multi-view numeric reductions. Build SSA for a pure iteration, following
//! at most one data-dependent diamond. The checked kernel runs the last
//! iteration so every VM temporary and tag is materialized at the poll.
use super::super::{Frame, Inst, Kernel, Kind, N, O, VIEW_BASE, View, Writer};
use std::mem::offset_of;

type Id = usize;

// IDs below N are incoming VM slots. New definitions share identical
// expressions, including repeated reads from the immutable view at i.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expr {
    Element(u8),
    Constant(u64),
    Abs(Id),
    Binary(O, Id, Id),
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

struct Reduction {
    index: u8,
    bound: u8,
    inputs: u16,
    nodes: Vec<Expr>,
    // (loop-carried VM slot, next value if true, next value if false)
    phis: Vec<(u8, Id, Id)>,
    condition: Option<Condition>,
}

fn copy(op: Inst) -> Option<(u8, u8)> {
    match op {
        Inst::Move(d, s) | Inst::CopyPrimitive(d, s) => Some((d, s)),
        _ => None,
    }
}

impl Reduction {
    fn read(kernel: Kernel<'_>) -> Option<Self> {
        if kernel.slots > kernel.width
            || kernel.width > N
            || kernel.arrays.len() > VIEW_BASE.len()
            || kernel.arrays.iter().any(|&(_, kind)| {
                !matches!(
                    kind,
                    Kind::F64
                        | Kind::I32
                        | Kind::F32
                        | Kind::Latin1
                        | Kind::Utf16
                        | Kind::Records(_)
                        | Kind::Column(_)
                )
            })
        {
            return None;
        }
        // Recognize i++ followed by the strict i < bound test. Check the
        // actual bound against the live view length on every entry.
        // The frontend can increment in place or retain the old and new
        // values in two temporaries. Both forms must update the tested slot.
        let (index, step) = match *kernel.ops {
            [Inst::Math(O::Inc, dst, src, _), ..] if dst == src => (dst, 1),
            [first, Inst::Math(O::Inc, inc, src, _), update, ..] => {
                let (tmp, index) = copy(first)?;
                if src != tmp || copy(update)? != (index, inc) || [tmp, inc].contains(&index) {
                    return None;
                }
                (index, 3)
            }
            _ => return None,
        };
        let [
            Inst::Move(alias, root),
            Inst::Field(len, field),
            Inst::Unless(lhs, rhs, false, usize::MAX),
            ..,
        ] = kernel.ops[step..]
        else {
            return None;
        };
        if (lhs, rhs) != (len, index)
            || kernel.roots & (1 << root) == 0
            || [alias, len].contains(&index)
        {
            return None;
        }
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
        for op in &kernel.ops[..step + 2] {
            state.set(op.destination()?, Value::Opaque);
        }
        state.set(index, Value::Index);
        let mut graph = Self {
            index,
            bound: field,
            inputs: 0,
            nodes: Vec::new(),
            phis: Vec::new(),
            condition: None,
        };
        let mut yes = state;
        let branch = graph.walk(kernel, &mut yes, step + 3)?;
        let mut no = yes;
        if let Flow::Branch(test, then_pc, else_pc) = branch {
            graph.condition = Some(test);
            if !matches!(graph.walk(kernel, &mut yes, then_pc)?, Flow::Complete)
                || !matches!(graph.walk(kernel, &mut no, else_pc)?, Flow::Complete)
            {
                return None;
            }
        }
        // A temporary written on only one path can survive the last iteration.
        // Carry it explicitly or decline the specialization.
        let visible = (1u16 << kernel.slots) - 1;
        if (yes.written ^ no.written) & visible & !graph.inputs != 0
            || graph.inputs & kernel.roots != 0
            || !graph.nodes.iter().any(|n| matches!(n, Expr::Element(_)))
            || !matches!(yes.slots[index as usize], Value::Index)
            || !matches!(no.slots[index as usize], Value::Index)
        {
            return None;
        }
        for i in 0..kernel.slots {
            if graph.inputs & (1 << i) != 0 {
                let (Value::Number(a), Value::Number(b)) = (yes.slots[i], no.slots[i]) else {
                    return None;
                };
                if a != i || b != i {
                    graph.phis.push((i as u8, a, b));
                }
            }
        }
        (!graph.phis.is_empty()).then_some(graph)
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

    fn number(&mut self, v: Value) -> Option<Id> {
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
                    if !matches!(v, Value::Index) {
                        self.number(v)?;
                    }
                    v
                }
                Inst::Index(_, view, key) if matches!(get(key), Value::Index) => {
                    let kind = k.arrays.get(view as usize)?.1;
                    let id = self.define(Expr::Element(view));
                    match kind {
                        // The checked final iteration must refresh last[view]
                        // for any row object visible to the VM at the poll.
                        Kind::Records(_) if self.condition.is_some() => return None,
                        Kind::Records(_) => Value::Row(id),
                        Kind::Latin1 | Kind::Utf16 => Value::Unit(id),
                        _ => Value::Number(id),
                    }
                }
                Inst::Project(_, s) => {
                    let Value::Row(id) = get(s) else { return None };
                    Value::Number(id)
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
                Inst::Abs(_, s) => {
                    let a = self.number(get(s))?;
                    Value::Number(self.define(Expr::Abs(a)))
                }
                Inst::Math(O::Pos, _, src, _) => Value::Number(self.number(get(src))?),
                Inst::Math(kind @ (O::Inc | O::Dec), _, src, _) => {
                    let lhs = self.number(get(src))?;
                    let one = self.define(Expr::Constant(1f64.to_bits()));
                    let op = if kind == O::Inc { O::Add } else { O::Sub };
                    Value::Number(self.define(Expr::Binary(op, lhs, one)))
                }
                Inst::Math(kind @ (O::Add | O::Sub | O::Mul), _, a, b) => {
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

// Entry and backedge values keep their XMM homes. Allocate only values
// reachable from a phi or the branch, recycling temporaries at last use.
impl Reduction {
    fn body(&self, w: &mut Writer, arrays: &[(u8, Kind)]) -> Option<usize> {
        let end = N + self.nodes.len();
        let mut last = vec![0; end];
        for &(_, a, b) in &self.phis {
            last[a] = end;
            last[b] = end;
        }
        if let Some(test) = self.condition {
            last[test.lhs] = end;
            last[test.rhs] = end;
        }
        for (i, node) in self.nodes.iter().enumerate().rev() {
            let id = N + i;
            if last[id] == 0 {
                continue;
            }
            match *node {
                Expr::Element(_) | Expr::Constant(_) => {}
                Expr::Abs(a) => last[a] = last[a].max(id),
                Expr::Binary(_, a, b) => {
                    last[a] = last[a].max(id);
                    last[b] = last[b].max(id);
                }
            }
        }
        let mut regs: Vec<u8> = (0..N as u8).collect();
        let mut free_at = [0; N];
        regs.resize(end, 0);
        // Constants survive backedges. Save the live index around MOVABS.
        w.mov(8, 0);
        for (i, node) in self.nodes.iter().enumerate() {
            if let Expr::Constant(bits) = *node
                && last[N + i] != 0
            {
                let r = (0..N).find(|&r| self.inputs & (1 << r) == 0 && free_at[r] == 0)?;
                regs[N + i] = r as u8;
                free_at[r] = end;
                last[N + i] = end;
                w.literal(r as u8, bits);
            }
        }
        w.mov(0, 8);
        let head = w.0.len();
        for (i, node) in self.nodes.iter().enumerate() {
            let id = N + i;
            if last[id] == 0 {
                continue;
            }
            if matches!(node, Expr::Constant(_)) {
                continue;
            }
            let reuse = if let Expr::Binary(_, a, _) = *node
                && last[a] == id
                && (a >= N || self.phis.contains(&(a as u8, id, id)))
            {
                Some(regs[a])
            } else {
                None
            };
            let d = reuse.or_else(|| {
                (0..N as u8).find(|&r| self.inputs & (1 << r) == 0 && free_at[r as usize] < id)
            })?;
            free_at[d as usize] = last[id];
            match *node {
                Expr::Constant(_) => unreachable!(),
                Expr::Element(v) => {
                    let base = VIEW_BASE[v as usize];
                    let kind = arrays[v as usize].1;
                    if matches!(kind, Kind::Latin1 | Kind::Utf16) {
                        // movzx r8d, [base + rax * width]; preserve the index.
                        let (opcode, scale) = if kind == Kind::Latin1 {
                            (0xb6, 0)
                        } else {
                            (0xb7, 0x40)
                        };
                        w.rex(8, base);
                        w.0.extend([0x0f, opcode, 0x04, scale | (base & 7)]);
                        w.xmm(0xf2, 0x2a, d, 8);
                    } else {
                        w.load_element(kind, d, base);
                    }
                }
                Expr::Abs(src) => {
                    w.copy_number(d, 14);
                    w.xmm(0x66, 0x55, d, regs[src]);
                }
                Expr::Binary(op, a, b) => {
                    if d != regs[a] {
                        w.copy_number(d, regs[a]);
                    }
                    let opcode = match op {
                        O::Add => 0x58,
                        O::Sub => 0x5c,
                        O::Mul => 0x59,
                        _ => return None,
                    };
                    w.xmm(0xf2, opcode, d, regs[b]);
                }
            }
            regs[id] = d;
        }
        // A parallel copy that depends on another old accumulator would
        // need a cycle-breaking temporary. Leave that case to the kernel.
        let commit = |w: &mut Writer, taken: bool| -> Option<()> {
            for &(dst, a, b) in &self.phis {
                let src = if taken { a } else { b };
                if src < N && src != dst as usize && self.phis.iter().any(|p| p.0 as usize == src) {
                    return None;
                }
                if dst != regs[src] {
                    w.copy_number(dst, regs[src]);
                }
            }
            Some(())
        };
        if let Some(test) = self.condition {
            w.xmm(0x66, 0x2e, regs[test.lhs], regs[test.rhs]);
            let otherwise = w.jcc(test.otherwise);
            commit(w, true)?;
            let join = w.jump();
            w.bind(otherwise, w.0.len());
            commit(w, false)?;
            w.bind(join, w.0.len());
        } else {
            commit(w, true)?;
        }
        Some(head)
    }

    fn emit(&self, arrays: &[(u8, Kind)]) -> Option<Vec<u8>> {
        let mut w = Writer::default();
        let mut skip = Vec::new();
        let value = |slot: u8| offset_of!(Frame, values) + 8 * slot as usize;
        for r in 0..N as u8 {
            if self.inputs & (1 << r) != 0 || r == self.index {
                w.0.extend([0x80, 0xbf]);
                w.0.extend(((offset_of!(Frame, tags) + r as usize) as u32).to_le_bytes());
                w.0.push(0);
                skip.push(w.jcc(0x85));
                w.scalar(0x10, r, value(r));
            }
        }
        if self.nodes.iter().any(|n| matches!(n, Expr::Abs(_))) {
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
        w.scalar(
            0x10,
            self.index,
            offset_of!(Frame, fields) + 8 * self.bound as usize,
        );
        w.xmm(0xf2, 0x2c, 2, self.index);
        w.0.extend([0x85, 0xd2]);
        skip.push(w.jcc(0x88));
        w.xmm(0xf2, 0x2a, 15, 2);
        w.xmm(0x66, 0x2e, 15, self.index);
        skip.push(w.jcc(0x8a));
        skip.push(w.jcc(0x85));
        for (v, &base) in VIEW_BASE[..arrays.len()].iter().enumerate() {
            let view = offset_of!(Frame, views) + size_of::<View>() * v;
            w.0.extend([0x48, 0x3b, 0x97]); // cmp rdx, [view.len]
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
        let head = self.body(&mut w, arrays)?;
        w.0.extend([0xff, 0xc0, 0x39, 0xd0]); // inc eax; cmp eax,edx
        let more = w.jcc(0x82);
        w.bind(more, head);
        w.0.extend([0xff, 0xc8]); // restore the last completed index
        w.xmm(0xf2, 0x2a, self.index, 0);
        w.scalar(0x11, self.index, value(self.index));
        for &(slot, ..) in &self.phis {
            w.scalar(0x11, slot, value(slot));
        }
        for j in skip {
            w.bind(j, w.0.len());
        }
        Some(w.0)
    }
}

pub(super) fn prefix(kernel: Kernel<'_>) -> Option<Vec<u8>> {
    Reduction::read(kernel)?.emit(kernel.arrays)
}

#[test]
fn reduction_prefix_matches_checked_frame_at_exits_and_polls() {
    use super::super::{Checks, generate};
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
        slots: 8,
        width: 8,
        roots: 0xe8,
        arrays: &arrays,
        ops: &ops,
        checks: &checks,
        prelude: &[],
        cache_views: false,
        reuse_index: 0,
    };
    let graph = Reduction::read(kernel).unwrap();
    assert_eq!(graph.nodes.len(), 6);
    assert!(prefix(kernel).is_some());
    let slow = generate(&kernel).unwrap().install().unwrap();
    let fast = super::inferno(kernel).unwrap().install().unwrap();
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
                for tag in [0, super::super::BOOLEAN] {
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
                    let run = |page: &super::super::Mmap, f: &mut Frame| unsafe {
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
    use super::super::Checks;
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
            slots: 5,
            width: 6,
            roots: 8,
            arrays: &arrays,
            ops: &ops,
            checks: &checks,
            prelude: &[],
            cache_views: false,
            reuse_index: 0,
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
