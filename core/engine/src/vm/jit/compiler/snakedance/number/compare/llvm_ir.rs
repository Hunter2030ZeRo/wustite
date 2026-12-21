use super::{Frame, Inst, Kind, LIMIT, O, Plan, offset_of, view_offsets};
use std::fmt::Write as _;

pub(super) fn lower(plan: &Plan) -> Option<String> {
    // O2 promotes the local slots to SSA. Keep strict floating-point semantics.
    let mut ir = String::from(
        "declare i32 @llvm.fptosi.sat.i32.f64(double)
define i32 @run(ptr %base) {
entry:
  %count = alloca i32
  store i32 0, ptr %count\n",
    );
    for r in 0..plan.width {
        let slot = offset_of!(Frame, values) + 8 * r;
        let tag = offset_of!(Frame, tags) + r;
        writeln!(
            ir,
            "  %p{r} = getelementptr i8, ptr %base, i64 {slot}
  %tag{r} = getelementptr i8, ptr %base, i64 {tag}
  %v{r} = alloca double
  %init{r} = load double, ptr %p{r}
  store double %init{r}, ptr %v{r}"
        )
        .ok()?;
    }
    ir.push_str("  br label %op0\n");
    for (i, &op) in plan.ops.iter().enumerate() {
        let next = i + 1;
        writeln!(ir, "op{i}:").ok()?;
        for r in plan.checks[i].inputs.into_iter().flatten() {
            writeln!(
                ir,
                "  %t{i}_{r} = load i8, ptr %tag{r}
  %ok{i}_{r} = icmp eq i8 %t{i}_{r}, 0
  br i1 %ok{i}_{r}, label %safe{i}_{r}, label %fail
safe{i}_{r}:"
            )
            .ok()?;
        }
        let dst = match op {
            Inst::Nop => {
                writeln!(ir, "  br label %op{next}").ok()?;
                continue;
            }
            Inst::Jump(t) => {
                writeln!(ir, "  br label %op{t}").ok()?;
                continue;
            }
            Inst::Unless(a, b, eq, t) => {
                let pred = if eq { "oge" } else { "ogt" };
                let dest = if t == usize::MAX {
                    "done".into()
                } else {
                    format!("op{t}")
                };
                writeln!(
                    ir,
                    "  %x{i} = load double, ptr %v{a}
  %y{i} = load double, ptr %v{b}
  %cond{i} = fcmp {pred} double %x{i}, %y{i}
  br i1 %cond{i}, label %op{next}, label %{dest}"
                )
                .ok()?;
                continue;
            }
            Inst::Set(dst, bits) => {
                writeln!(ir, "  %out{i} = bitcast i64 {bits} to double").ok()?;
                dst
            }
            Inst::Move(dst, r) | Inst::Project(dst, r) => {
                writeln!(ir, "  %out{i} = load double, ptr %v{r}").ok()?;
                dst
            }
            Inst::Field(dst, k) => {
                let off = offset_of!(Frame, fields) + 8 * k as usize;
                writeln!(
                    ir,
                    "  %field{i} = getelementptr i8, ptr %base, i64 {off}
  %out{i} = load double, ptr %field{i}"
                )
                .ok()?;
                dst
            }
            Inst::Math(kind, dst, a, b) => {
                let opcode = match kind {
                    O::Inc | O::Add => "fadd",
                    O::Dec | O::Sub => "fsub",
                    O::Mul => "fmul",
                    O::Div => "fdiv",
                    _ => return None,
                };
                let rhs = if matches!(kind, O::Inc | O::Dec) {
                    "1.0".into()
                } else {
                    writeln!(ir, "  %y{i} = load double, ptr %v{b}").ok()?;
                    format!("%y{i}")
                };
                writeln!(
                    ir,
                    "  %x{i} = load double, ptr %v{a}
  %out{i} = {opcode} double %x{i}, {rhs}"
                )
                .ok()?;
                dst
            }
            Inst::Rem(dst, key, divisor) => {
                writeln!(
                    ir,
                    "  %k{i} = load double, ptr %v{key}
  %bits{i} = bitcast double %k{i} to i64
  %positive{i} = icmp sge i64 %bits{i}, 0
  %n{i} = call i32 @llvm.fptosi.sat.i32.f64(double %k{i})
  %back{i} = sitofp i32 %n{i} to double
  %exact{i} = fcmp oeq double %back{i}, %k{i}
  %valid{i} = and i1 %positive{i}, %exact{i}
  br i1 %valid{i}, label %mod{i}, label %fail
mod{i}:
  %rem{i} = urem i32 %n{i}, {divisor}
  %out{i} = sitofp i32 %rem{i} to double"
                )
                .ok()?;
                dst
            }
            Inst::Index(dst, v, key) => {
                let (data, len, last) = view_offsets(v);
                let kind = plan.arrays[v as usize].1;
                let ty = match kind {
                    Kind::U8 => "i8",
                    Kind::I32 => "i32",
                    Kind::F32 => "float",
                    Kind::F64 | Kind::Records(_) | Kind::Column(_) => "double",
                };
                // Plain fptosi would yield poison for NaN or out-of-range values.
                writeln!(
                    ir,
                    "  %key{i} = load double, ptr %v{key}
  %index{i} = call i32 @llvm.fptosi.sat.i32.f64(double %key{i})
  %back{i} = sitofp i32 %index{i} to double
  %exact{i} = fcmp oeq double %key{i}, %back{i}
  %wide{i} = sext i32 %index{i} to i64
  %lp{i} = getelementptr i8, ptr %base, i64 {len}
  %length{i} = load i64, ptr %lp{i}
  %inside{i} = icmp ult i64 %wide{i}, %length{i}
  %valid{i} = and i1 %inside{i}, %exact{i}
  br i1 %valid{i}, label %read{i}, label %fail
read{i}:
  %dp{i} = getelementptr i8, ptr %base, i64 {data}
  %ptr{i} = load ptr, ptr %dp{i}
  %addr{i} = getelementptr {ty}, ptr %ptr{i}, i64 %wide{i}"
                )
                .ok()?;
                if ty == "double" {
                    writeln!(ir, "  %out{i} = load double, ptr %addr{i}, align 1").ok()?;
                } else {
                    let cast = match kind {
                        Kind::U8 => "uitofp",
                        Kind::I32 => "sitofp",
                        Kind::F32 => "fpext",
                        _ => return None,
                    };
                    writeln!(
                        ir,
                        "  %raw{i} = load {ty}, ptr %addr{i}, align 1
  %out{i} = {cast} {ty} %raw{i} to double"
                    )
                    .ok()?;
                }
                if matches!(kind, Kind::Records(_)) {
                    writeln!(
                        ir,
                        "  %last{i} = getelementptr i8, ptr %base, i64 {last}
  store i32 %index{i}, ptr %last{i}"
                    )
                    .ok()?;
                }
                dst
            }
        };
        writeln!(ir, "  store double %out{i}, ptr %v{dst}").ok()?;
        if let Some(t) = plan.checks[i].tag {
            writeln!(ir, "  store i8 {t}, ptr %tag{dst}").ok()?;
        }
        writeln!(ir, "  br label %op{next}").ok()?;
    }
    writeln!(
        ir,
        "op{}:
  %n = load i32, ptr %count
  %inc = add i32 %n, 1
  store i32 %inc, ptr %count
  %more = icmp ult i32 %inc, {LIMIT}
  br i1 %more, label %op0, label %done
fail:
  ret i32 -1
done:",
        plan.ops.len()
    )
    .ok()?;
    for r in 0..plan.regs.len() {
        writeln!(
            ir,
            "  %final{r} = load double, ptr %v{r}
  store double %final{r}, ptr %p{r}"
        )
        .ok()?;
    }
    ir.push_str("  %result = load i32, ptr %count\n  ret i32 %result\n}\n");
    Some(ir)
}
