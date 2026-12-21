use super::{Frame, Inst, Kind, LIMIT, O, Plan, offset_of, view_offsets};
use cranelift_codegen::ir::{
    Block, InstBuilder, MemFlagsData, Value,
    condcodes::{FloatCC, IntCC},
    immediates::Ieee64,
    types::{F32, F64, I8, I32, I64},
};
use cranelift_frontend::FunctionBuilder;

fn guard(b: &mut FunctionBuilder<'_>, ok: Value, fail: Block) {
    let next = b.create_block();
    b.ins().brif(ok, next, &[], fail, &[]);
    b.switch_to_block(next);
}

pub(super) fn lower(b: &mut FunctionBuilder<'_>, p: &Plan) -> Option<()> {
    let mem = MemFlagsData::new();
    let entry = b.create_block();
    let done = b.create_block();
    let fail = b.create_block();
    let labels: Vec<_> = (0..=p.ops.len()).map(|_| b.create_block()).collect();
    b.switch_to_block(entry);
    b.append_block_params_for_function_params(entry);
    let base = b.block_params(entry)[0];
    let count = b.declare_var(I32);
    let zero = b.ins().iconst(I32, 0);
    b.def_var(count, zero);
    let slot = |r: usize| (offset_of!(Frame, values) + 8 * r) as i32;
    let tag = |r: u8| offset_of!(Frame, tags) as i32 + i32::from(r);
    let vars: Vec<_> = (0..p.width)
        .map(|r| {
            let v = b.declare_var(F64);
            let x = b.ins().load(F64, mem, base, slot(r));
            b.def_var(v, x);
            v
        })
        .collect();
    let var = |r: u8| vars[r as usize];
    b.ins().jump(labels[0], &[]);
    for (i, &op) in p.ops.iter().enumerate() {
        b.switch_to_block(labels[i]);
        for r in p.checks[i].inputs.into_iter().flatten() {
            let t = b.ins().load(I8, mem, base, tag(r));
            let ok = b.ins().icmp_imm_u(IntCC::Equal, t, 0);
            guard(b, ok, fail);
        }
        let (d, x) = match op {
            Inst::Nop => {
                b.ins().jump(labels[i + 1], &[]);
                continue;
            }
            Inst::Jump(t) => {
                b.ins().jump(labels[t], &[]);
                continue;
            }
            Inst::Unless(a, c, eq, t) => {
                let x = b.use_var(var(a));
                let y = b.use_var(var(c));
                let ok = b.ins().fcmp(
                    if eq {
                        FloatCC::GreaterThanOrEqual
                    } else {
                        FloatCC::GreaterThan
                    },
                    x,
                    y,
                );
                let exit = if t == usize::MAX { done } else { labels[t] };
                b.ins().brif(ok, labels[i + 1], &[], exit, &[]);
                continue;
            }
            Inst::Set(d, v) => (d, b.ins().f64const(Ieee64::with_bits(v))),
            Inst::Field(d, k) => (
                d,
                b.ins().load(
                    F64,
                    mem,
                    base,
                    offset_of!(Frame, fields) as i32 + 8 * i32::from(k),
                ),
            ),
            Inst::Move(d, s) | Inst::Project(d, s) => (d, b.use_var(var(s))),
            Inst::Math(kind, d, a, c) => {
                let x = b.use_var(var(a));
                let y = if matches!(kind, O::Inc | O::Dec) {
                    b.ins().f64const(1.0)
                } else {
                    b.use_var(var(c))
                };
                (
                    d,
                    match kind {
                        O::Inc | O::Add => b.ins().fadd(x, y),
                        O::Dec | O::Sub => b.ins().fsub(x, y),
                        O::Mul => b.ins().fmul(x, y),
                        O::Div => b.ins().fdiv(x, y),
                        _ => return None,
                    },
                )
            }
            Inst::Rem(d, key, divisor) => {
                let k = b.use_var(var(key));
                let bits = b.ins().bitcast(I64, mem, k);
                let positive = b.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, bits, 0);
                guard(b, positive, fail);
                let n = b.ins().fcvt_to_sint_sat(I32, k);
                let back = b.ins().fcvt_from_sint(F64, n);
                let exact = b.ins().fcmp(FloatCC::Equal, k, back);
                guard(b, exact, fail);
                let div = b.ins().iconst(I32, i64::from(divisor));
                let rem = b.ins().urem(n, div);
                (d, b.ins().fcvt_from_sint(F64, rem))
            }
            Inst::Index(d, v, key) => {
                let (data, len, last) = view_offsets(v);
                let k = b.use_var(var(key));
                let index = b.ins().fcvt_to_sint_sat(I32, k);
                let back = b.ins().fcvt_from_sint(F64, index);
                let exact = b.ins().fcmp(FloatCC::Equal, back, k);
                guard(b, exact, fail);
                let wide = b.ins().sextend(I64, index);
                let length = b.ins().load(I64, mem, base, len);
                // Negative signed indices compare above every valid view length.
                let inside = b.ins().icmp(IntCC::UnsignedLessThan, wide, length);
                guard(b, inside, fail);
                let kind = p.arrays[v as usize].1;
                let ty = match kind {
                    Kind::U8 => I8,
                    Kind::I32 => I32,
                    Kind::F32 => F32,
                    Kind::F64 | Kind::Records(_) | Kind::Column(_) => F64,
                };
                let off = b.ins().imul_imm_u(wide, i64::from(ty.bytes()));
                let ptr = b.ins().load(I64, mem, base, data);
                let addr = b.ins().iadd(ptr, off);
                let raw = b.ins().load(ty, mem, addr, 0);
                (
                    d,
                    match kind {
                        Kind::U8 => {
                            let n = b.ins().uextend(I32, raw);
                            b.ins().fcvt_from_sint(F64, n)
                        }
                        Kind::I32 => b.ins().fcvt_from_sint(F64, raw),
                        Kind::F32 => b.ins().fpromote(F64, raw),
                        Kind::F64 | Kind::Column(_) => raw,
                        Kind::Records(_) => {
                            b.ins().store(mem, index, base, last);
                            raw
                        }
                    },
                )
            }
        };
        b.def_var(var(d), x);
        if let Some(t) = p.checks[i].tag {
            let val = b.ins().iconst(I8, i64::from(t));
            b.ins().store(mem, val, base, tag(d));
        }
        b.ins().jump(labels[i + 1], &[]);
    }
    b.switch_to_block(labels[p.ops.len()]);
    let n = b.use_var(count);
    let inc = b.ins().iadd_imm_u(n, 1);
    b.def_var(count, inc);
    let more = b
        .ins()
        .icmp_imm_u(IntCC::UnsignedLessThan, inc, i64::from(LIMIT));
    b.ins().brif(more, labels[0], &[], done, &[]);
    b.switch_to_block(done);
    for (i, v) in vars.into_iter().enumerate() {
        let x = b.use_var(v);
        b.ins().store(mem, x, base, slot(i));
    }
    let n = b.use_var(count);
    b.ins().return_(&[n]);
    b.switch_to_block(fail);
    let bad = b.ins().iconst(I32, -1);
    b.ins().return_(&[bad]);
    Some(())
}
