use super::super::lowering::{LIMIT, Op, Plan, SIDE_UNIT, Target};
use cranelift_codegen::ir::{
    AbiParam, InstBuilder, MemFlagsData,
    condcodes::IntCC,
    types::{I32, I64},
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};

pub(in crate::vm::jit) struct Compiled {
    pub entry: *const u8,
    module: Option<JITModule>,
}

impl Drop for Compiled {
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            // SAFETY: entry never escapes Code::run. Replacements happen only
            // between calls, and the module has no external users.
            unsafe {
                module.free_memory();
            }
        }
    }
}

pub(super) fn compile(plan: &Plan) -> Option<Compiled> {
    compile_ir(|b| lower(b, plan))
}

pub(super) fn compile_ir(
    lower: impl FnOnce(&mut FunctionBuilder<'_>) -> Option<()>,
) -> Option<Compiled> {
    let builder =
        JITBuilder::with_flags(&[("opt_level", "speed")], default_libcall_names()).ok()?;
    let mut owner = Compiled {
        entry: std::ptr::null(),
        module: Some(JITModule::new(builder)),
    };
    let module = owner.module.as_mut()?;
    let mut ctx = module.make_context();
    ctx.func.signature.params.push(AbiParam::new(I64));
    ctx.func.signature.returns.push(AbiParam::new(I32));
    let id = module
        .declare_anonymous_function(&ctx.func.signature)
        .ok()?;
    let mut fctx = FunctionBuilderContext::new();
    let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
    lower(&mut b)?;
    b.seal_all_blocks();
    b.finalize(module.target_config());
    module.define_function(id, &mut ctx).ok()?;
    module.finalize_definitions().ok()?;
    owner.entry = module.get_finalized_function(id);
    Some(owner)
}

fn lower(b: &mut FunctionBuilder<'_>, plan: &Plan) -> Option<()> {
    let entry = b.create_block();
    let head = b.create_block();
    let done = b.create_block();
    let fail = b.create_block();
    b.switch_to_block(entry);
    b.append_block_params_for_function_params(entry);
    let base = b.block_params(entry)[0];
    let counter = b.declare_var(I32);
    let zero = b.ins().iconst(I32, 0);
    b.def_var(counter, zero);
    let vars: Vec<_> = (0..plan.regs.len())
        .map(|i| {
            let v = b.declare_var(I32);
            let x = b.ins().load(I32, MemFlagsData::new(), base, (4 * i) as i32);
            b.def_var(v, x);
            v
        })
        .collect();
    b.ins().jump(head, &[]);
    b.switch_to_block(head);
    let labels: Vec<_> = (0..=plan.ops.len())
        .map(|i| (plan.joins & (1 << i) != 0).then(|| b.create_block()))
        .collect();
    let mut jumped = false;
    for (i, &op) in plan.ops.iter().enumerate() {
        if let Some(label) = labels[i] {
            if !jumped {
                b.ins().jump(label, &[]);
            }
            b.switch_to_block(label);
        }
        jumped = false;
        let (d, value) = match op {
            Op::Set(d, n) => (d, b.ins().iconst(I32, i64::from(n))),
            Op::Mov(d, s) => (d, b.use_var(vars[s])),
            Op::Jump(t) => {
                b.ins().jump(labels[t]?, &[]);
                jumped = true;
                continue;
            }
            Op::Branch {
                a,
                b: c,
                lt,
                target,
            } => {
                let x = b.use_var(vars[a]);
                let y = b.use_var(vars[c]);
                let cc = if lt {
                    IntCC::SignedLessThan
                } else {
                    IntCC::SignedGreaterThanOrEqual
                };
                let cond = b.ins().icmp(cc, x, y);
                let next = b.create_block();
                let destination = match target {
                    Target::Done => done,
                    Target::Local(i) => labels[i]?,
                    Target::Side(_) => b.create_block(),
                };
                b.ins().brif(cond, destination, &[], next, &[]);
                if let Target::Side(id) = target {
                    b.switch_to_block(destination);
                    let n = b.use_var(counter);
                    let tag = b.ins().iconst(I32, i64::from((id as i32 + 1) * SIDE_UNIT));
                    let result = b.ins().bor(n, tag);
                    b.def_var(counter, result);
                    b.ins().jump(done, &[]);
                }
                b.switch_to_block(next);
                continue;
            }
            Op::Step(d, a, _) | Op::Add(d, a, _) | Op::Sub(d, a, _) => {
                let x = b.use_var(vars[a]);
                let y = match op {
                    Op::Step(_, _, step) => b.ins().iconst(I32, i64::from(step)),
                    Op::Add(_, _, c) | Op::Sub(_, _, c) => b.use_var(vars[c]),
                    _ => unreachable!(),
                };
                let (v, overflow) = if matches!(op, Op::Sub(..)) {
                    b.ins().ssub_overflow(x, y)
                } else {
                    b.ins().sadd_overflow(x, y)
                };
                let next = b.create_block();
                b.ins().brif(overflow, fail, &[], next, &[]);
                b.switch_to_block(next);
                (d, v)
            }
        };
        b.def_var(vars[d], value);
    }
    if let Some(label) = labels[plan.ops.len()] {
        if !jumped {
            b.ins().jump(label, &[]);
        }
        b.switch_to_block(label);
    }
    let n = b.use_var(counter);
    let inc = b.ins().iadd_imm_u(n, 1);
    b.def_var(counter, inc);
    let more = b
        .ins()
        .icmp_imm_u(IntCC::UnsignedLessThan, inc, i64::from(LIMIT));
    b.ins().brif(more, head, &[], done, &[]);
    b.switch_to_block(done);
    for (i, var) in vars.into_iter().enumerate() {
        if plan.writes & (1 << i) == 0 {
            continue;
        }
        let x = b.use_var(var);
        b.ins().store(MemFlagsData::new(), x, base, (i * 4) as i32);
    }
    let n = b.use_var(counter);
    b.ins().return_(&[n]);
    b.switch_to_block(fail);
    let minus = b.ins().iconst(I32, -1);
    b.ins().return_(&[minus]);
    Some(())
}
