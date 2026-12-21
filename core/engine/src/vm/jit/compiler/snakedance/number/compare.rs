//! Pin one emitter for the whole process. Do not silently substitute another
//! tier on failure. All three use the same Plan, frame and VM commit path.
use super::{Executable, Frame, Inst, Kind, LIMIT, N, O, Plan, View, emit};
use crate::vm::jit::compiler::{clif, llvm};
use std::{
    mem::{offset_of, size_of},
    sync::OnceLock,
};

mod cranelift;
mod llvm_ir;

pub(super) fn compile(plan: &Plan) -> Option<Executable> {
    static BACKEND: OnceLock<String> = OnceLock::new();
    match BACKEND
        .get_or_init(|| {
            std::env::var("WUSTITE_NUMBER_BACKEND").unwrap_or_else(|_| "snakedance".into())
        })
        .as_str()
    {
        "snakedance" => Some(Executable::SnakeDance(emit(plan)?)),
        "cranelift" => Some(Executable::Cranelift(Box::new(clif::compile_ir(|b| {
            cranelift::lower(b, plan)
        })?))),
        "llvm" => Some(Executable::Llvm(llvm::compile_ir(&llvm_ir::lower(plan)?)?)),
        _ => None,
    }
}

impl Plan {
    fn guards(&self, op: Inst) -> impl Iterator<Item = u8> + '_ {
        let pair = match op {
            Inst::Math(_, _, a, b) | Inst::Unless(a, b, _, _) => [Some(a), (a != b).then_some(b)],
            Inst::Move(_, s) if self.roots & (1 << s) == 0 => [Some(s), None],
            Inst::Rem(_, key, _) | Inst::Index(_, _, key) => [Some(key), None],
            _ => [None, None],
        };
        pair.into_iter()
            .flatten()
            .filter(|r| self.tagged & (1 << r) != 0)
    }

    fn tag(&self, op: Inst, d: u8) -> Option<u8> {
        if self.tagged & (1 << d) == 0 {
            return None;
        }
        Some(match op {
            Inst::Move(_, s) if self.roots & (1 << s) != 0 => s + 1,
            Inst::Index(_, v, _) if matches!(self.arrays[v as usize].1, Kind::Records(_)) => {
                N as u8 + 1 + v
            }
            _ => 0,
        })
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
