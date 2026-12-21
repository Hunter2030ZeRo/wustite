//! Upper tiers consume the exact guarded Number plan installed by tier one.
use super::{Executable, Frame, Inst, Kind, LIMIT, O, Plan, View};
use crate::vm::jit::compiler::clif;
#[cfg(feature = "jit-llvm")]
use crate::vm::jit::compiler::llvm;
use std::mem::{offset_of, size_of};

mod cranelift;
#[cfg(feature = "jit-llvm")]
mod llvm_ir;

pub(super) fn upper(plan: &Plan, tier: usize) -> Option<Executable> {
    match tier {
        1 => Some(Executable::Cranelift(Box::new(clif::compile_ir(|b| {
            cranelift::lower(b, plan)
        })?))),
        #[cfg(feature = "jit-llvm")]
        2 => Some(Executable::Llvm(llvm::compile_ir(&llvm_ir::lower(plan)?)?)),
        _ => None,
    }
}

#[cfg(feature = "jit-number-bench")]
pub(super) fn compile(plan: &Plan) -> Option<Executable> {
    use std::sync::OnceLock;
    static BACKEND: OnceLock<String> = OnceLock::new();
    match BACKEND
        .get_or_init(|| {
            std::env::var("WUSTITE_NUMBER_BACKEND").unwrap_or_else(|_| "snakedance".into())
        })
        .as_str()
    {
        "snakedance" => Some(Executable::SnakeDance(super::emit(plan)?)),
        "cranelift" => upper(plan, 1),
        "llvm" => upper(plan, 2),
        _ => None,
    }
}

fn view_offsets(v: u8) -> (i32, i32, i32) {
    let base = offset_of!(Frame, views) + size_of::<View>() * v as usize;
    (
        (base + offset_of!(View, data)) as i32,
        (base + offset_of!(View, len)) as i32,
        (offset_of!(Frame, last) + 4 * v as usize) as i32,
    )
}
