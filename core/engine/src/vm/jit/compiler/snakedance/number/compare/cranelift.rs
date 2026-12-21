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

pub(super) fn lower(builder: &mut FunctionBuilder<'_>, plan: &Plan) -> Option<()> {
    let mem = MemFlagsData::new();
    let entry = builder.create_block();
    let done = builder.create_block();
    let fail = builder.create_block();
    let labels: Vec<_> = (0..=plan.ops.len())
        .map(|_| builder.create_block())
        .collect();
    builder.switch_to_block(entry);
    builder.append_block_params_for_function_params(entry);
    let base = builder.block_params(entry)[0];
    let count = builder.declare_var(I32);
    let zero = builder.ins().iconst(I32, 0);
    builder.def_var(count, zero);
    let slot = |r: usize| (offset_of!(Frame, values) + 8 * r) as i32;
    let tag = |r: u8| offset_of!(Frame, tags) as i32 + i32::from(r);
    let vars: Vec<_> = (0..plan.width)
        .map(|r| {
            let v = builder.declare_var(F64);
            let value = builder.ins().load(F64, mem, base, slot(r));
            builder.def_var(v, value);
            v
        })
        .collect();
    let var = |r: u8| vars[r as usize];
    builder.ins().jump(labels[0], &[]);
    for (index_in_plan, &op) in plan.ops.iter().enumerate() {
        builder.switch_to_block(labels[index_in_plan]);
        for r in plan.checks[index_in_plan].inputs.into_iter().flatten() {
            let t = builder.ins().load(I8, mem, base, tag(r));
            let ok = builder.ins().icmp_imm_u(IntCC::Equal, t, 0);
            guard(builder, ok, fail);
        }
        let (dst, value) = match op {
            Inst::Nop => {
                builder.ins().jump(labels[index_in_plan + 1], &[]);
                continue;
            }
            Inst::Jump(t) => {
                builder.ins().jump(labels[t], &[]);
                continue;
            }
            Inst::Unless(a, c, eq, t) => {
                let value = builder.use_var(var(a));
                let rhs = builder.use_var(var(c));
                let ok = builder.ins().fcmp(
                    if eq {
                        FloatCC::GreaterThanOrEqual
                    } else {
                        FloatCC::GreaterThan
                    },
                    value,
                    rhs,
                );
                let exit = if t == usize::MAX { done } else { labels[t] };
                builder
                    .ins()
                    .brif(ok, labels[index_in_plan + 1], &[], exit, &[]);
                continue;
            }
            Inst::Set(dst, v) => (dst, builder.ins().f64const(Ieee64::with_bits(v))),
            Inst::Field(dst, k) => (
                dst,
                builder.ins().load(
                    F64,
                    mem,
                    base,
                    offset_of!(Frame, fields) as i32 + 8 * i32::from(k),
                ),
            ),
            Inst::Move(dst, s) | Inst::Project(dst, s) => (dst, builder.use_var(var(s))),
            Inst::Math(kind, dst, a, c) => {
                let value = builder.use_var(var(a));
                let rhs = if matches!(kind, O::Inc | O::Dec) {
                    builder.ins().f64const(1.0)
                } else {
                    builder.use_var(var(c))
                };
                (
                    dst,
                    match kind {
                        O::Inc | O::Add => builder.ins().fadd(value, rhs),
                        O::Dec | O::Sub => builder.ins().fsub(value, rhs),
                        O::Mul => builder.ins().fmul(value, rhs),
                        O::Div => builder.ins().fdiv(value, rhs),
                        _ => return None,
                    },
                )
            }
            Inst::Rem(dst, key, divisor) => {
                let k = builder.use_var(var(key));
                let bits = builder.ins().bitcast(I64, mem, k);
                let positive = builder
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, bits, 0);
                guard(builder, positive, fail);
                let n = builder.ins().fcvt_to_sint_sat(I32, k);
                let back = builder.ins().fcvt_from_sint(F64, n);
                let exact = builder.ins().fcmp(FloatCC::Equal, k, back);
                guard(builder, exact, fail);
                let div = builder.ins().iconst(I32, i64::from(divisor));
                let rem = builder.ins().urem(n, div);
                (dst, builder.ins().fcvt_from_sint(F64, rem))
            }
            Inst::Index(dst, v, key) => {
                let (data, len, last) = view_offsets(v);
                let k = builder.use_var(var(key));
                let index = builder.ins().fcvt_to_sint_sat(I32, k);
                let back = builder.ins().fcvt_from_sint(F64, index);
                let exact = builder.ins().fcmp(FloatCC::Equal, back, k);
                guard(builder, exact, fail);
                let wide = builder.ins().sextend(I64, index);
                let length = builder.ins().load(I64, mem, base, len);
                // Negative signed indices compare above every valid view length.
                let inside = builder.ins().icmp(IntCC::UnsignedLessThan, wide, length);
                guard(builder, inside, fail);
                let kind = plan.arrays[v as usize].1;
                let ty = match kind {
                    Kind::U8 => I8,
                    Kind::I32 => I32,
                    Kind::F32 => F32,
                    Kind::F64 | Kind::Records(_) | Kind::Column(_) => F64,
                };
                let off = builder.ins().imul_imm_u(wide, i64::from(ty.bytes()));
                let ptr = builder.ins().load(I64, mem, base, data);
                let addr = builder.ins().iadd(ptr, off);
                let raw = builder.ins().load(ty, mem, addr, 0);
                (
                    dst,
                    match kind {
                        Kind::U8 => {
                            let n = builder.ins().uextend(I32, raw);
                            builder.ins().fcvt_from_sint(F64, n)
                        }
                        Kind::I32 => builder.ins().fcvt_from_sint(F64, raw),
                        Kind::F32 => builder.ins().fpromote(F64, raw),
                        Kind::F64 | Kind::Column(_) => raw,
                        Kind::Records(_) => {
                            builder.ins().store(mem, index, base, last);
                            raw
                        }
                    },
                )
            }
        };
        builder.def_var(var(dst), value);
        if let Some(t) = plan.checks[index_in_plan].tag {
            let val = builder.ins().iconst(I8, i64::from(t));
            builder.ins().store(mem, val, base, tag(dst));
        }
        builder.ins().jump(labels[index_in_plan + 1], &[]);
    }
    builder.switch_to_block(labels[plan.ops.len()]);
    let n = builder.use_var(count);
    let inc = builder.ins().iadd_imm_u(n, 1);
    builder.def_var(count, inc);
    let more = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedLessThan, inc, i64::from(LIMIT));
    builder.ins().brif(more, labels[0], &[], done, &[]);
    builder.switch_to_block(done);
    for (index_in_plan, v) in vars.into_iter().enumerate() {
        let value = builder.use_var(v);
        builder.ins().store(mem, value, base, slot(index_in_plan));
    }
    let n = builder.use_var(count);
    builder.ins().return_(&[n]);
    builder.switch_to_block(fail);
    let bad = builder.ins().iconst(I32, -1);
    builder.ins().return_(&[bad]);
    Some(())
}
