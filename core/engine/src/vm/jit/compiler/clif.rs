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

fn lower(builder: &mut FunctionBuilder<'_>, plan: &Plan) -> Option<()> {
    let entry = builder.create_block();
    let head = builder.create_block();
    let done = builder.create_block();
    let fail = builder.create_block();
    builder.switch_to_block(entry);
    builder.append_block_params_for_function_params(entry);
    let base = builder.block_params(entry)[0];
    let counter = builder.declare_var(I32);
    let zero = builder.ins().iconst(I32, 0);
    builder.def_var(counter, zero);
    let vars: Vec<_> = (0..plan.regs.len())
        .map(|i| {
            let result = builder.declare_var(I32);
            let left = builder
                .ins()
                .load(I32, MemFlagsData::new(), base, (4 * i) as i32);
            builder.def_var(result, left);
            result
        })
        .collect();
    builder.ins().jump(head, &[]);
    builder.switch_to_block(head);
    let labels: Vec<_> = (0..=plan.ops.len())
        .map(|i| (plan.joins & (1 << i) != 0).then(|| builder.create_block()))
        .collect();
    let mut jumped = false;
    for (i, &op) in plan.ops.iter().enumerate() {
        if let Some(label) = labels[i] {
            if !jumped {
                builder.ins().jump(label, &[]);
            }
            builder.switch_to_block(label);
        }
        jumped = false;
        let (dst, value) = match op {
            Op::Set(dst, n) => (dst, builder.ins().iconst(I32, i64::from(n))),
            Op::Mov(dst, s) => (dst, builder.use_var(vars[s])),
            Op::Jump(t) => {
                builder.ins().jump(labels[t]?, &[]);
                jumped = true;
                continue;
            }
            Op::Branch {
                a,
                b: c,
                lt,
                target,
            } => {
                let left = builder.use_var(vars[a]);
                let right = builder.use_var(vars[c]);
                let cc = if lt {
                    IntCC::SignedLessThan
                } else {
                    IntCC::SignedGreaterThanOrEqual
                };
                let cond = builder.ins().icmp(cc, left, right);
                let next = builder.create_block();
                let destination = match target {
                    Target::Done => done,
                    Target::Local(i) => labels[i]?,
                    Target::Side(_) => builder.create_block(),
                };
                builder.ins().brif(cond, destination, &[], next, &[]);
                if let Target::Side(id) = target {
                    builder.switch_to_block(destination);
                    let n = builder.use_var(counter);
                    let tag = builder
                        .ins()
                        .iconst(I32, i64::from((id as i32 + 1) * SIDE_UNIT));
                    let result = builder.ins().bor(n, tag);
                    builder.def_var(counter, result);
                    builder.ins().jump(done, &[]);
                }
                builder.switch_to_block(next);
                continue;
            }
            Op::Step(dst, a, _) | Op::Add(dst, a, _) | Op::Sub(dst, a, _) => {
                let left = builder.use_var(vars[a]);
                let right = match op {
                    Op::Step(_, _, step) => builder.ins().iconst(I32, i64::from(step)),
                    Op::Add(_, _, c) | Op::Sub(_, _, c) => builder.use_var(vars[c]),
                    _ => unreachable!(),
                };
                let (result, overflow) = if matches!(op, Op::Sub(..)) {
                    builder.ins().ssub_overflow(left, right)
                } else {
                    builder.ins().sadd_overflow(left, right)
                };
                let next = builder.create_block();
                builder.ins().brif(overflow, fail, &[], next, &[]);
                builder.switch_to_block(next);
                (dst, result)
            }
        };
        builder.def_var(vars[dst], value);
    }
    if let Some(label) = labels[plan.ops.len()] {
        if !jumped {
            builder.ins().jump(label, &[]);
        }
        builder.switch_to_block(label);
    }
    let n = builder.use_var(counter);
    let inc = builder.ins().iadd_imm_u(n, 1);
    builder.def_var(counter, inc);
    let more = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedLessThan, inc, i64::from(LIMIT));
    builder.ins().brif(more, head, &[], done, &[]);
    builder.switch_to_block(done);
    for (i, var) in vars.into_iter().enumerate() {
        if plan.writes & (1 << i) == 0 {
            continue;
        }
        let left = builder.use_var(var);
        builder
            .ins()
            .store(MemFlagsData::new(), left, base, (i * 4) as i32);
    }
    let n = builder.use_var(counter);
    builder.ins().return_(&[n]);
    builder.switch_to_block(fail);
    let minus = builder.ins().iconst(I32, -1);
    builder.ins().return_(&[minus]);
    Some(())
}
