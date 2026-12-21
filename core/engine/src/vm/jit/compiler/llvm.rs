//! Optional Linux libLLVM backend. Textual IR keeps the C API surface small.
//! Only validated indices and integer constants are interpolated.
use super::super::lowering::{LIMIT, Op, Plan, SIDE_UNIT, Target};
use std::{
    ffi::{c_char, c_void},
    fmt::Write as _,
    ptr::null_mut,
    sync::Once,
};

type Handle = *mut c_void;

#[link(name = "LLVM")]
unsafe extern "C" {
    fn LLVMInitializeX86TargetInfo();
    fn LLVMInitializeX86Target();
    fn LLVMInitializeX86TargetMC();
    fn LLVMInitializeX86AsmPrinter();
    fn LLVMLinkInMCJIT();
    fn LLVMContextCreate() -> Handle;
    fn LLVMContextDispose(ctx: Handle);
    fn LLVMCreateMemoryBufferWithMemoryRangeCopy(
        data: *const c_char,
        len: usize,
        name: *const c_char,
    ) -> Handle;
    fn LLVMParseIRInContext(
        ctx: Handle,
        buf: Handle,
        module: *mut Handle,
        err: *mut *mut c_char,
    ) -> i32;
    fn LLVMVerifyModule(module: Handle, action: i32, err: *mut *mut c_char) -> i32;
    fn LLVMDisposeModule(module: Handle);
    fn LLVMDisposeMessage(msg: *mut c_char);
    fn LLVMCreatePassBuilderOptions() -> Handle;
    fn LLVMDisposePassBuilderOptions(options: Handle);
    fn LLVMRunPasses(
        module: Handle,
        passes: *const c_char,
        machine: Handle,
        options: Handle,
    ) -> Handle;
    fn LLVMConsumeError(err: Handle);
    fn LLVMCreateJITCompilerForModule(
        engine: *mut Handle,
        module: Handle,
        opt: u32,
        err: *mut *mut c_char,
    ) -> i32;
    fn LLVMGetFunctionAddress(engine: Handle, name: *const c_char) -> u64;
    fn LLVMDisposeExecutionEngine(engine: Handle);
}

pub(in crate::vm::jit) struct Compiled {
    pub entry: *const u8,
    engine: Handle,
    ctx: Handle,
}

impl Drop for Compiled {
    fn drop(&mut self) {
        // SAFETY: sole owner. MCJIT must release its module before the context.
        unsafe {
            if !self.engine.is_null() {
                LLVMDisposeExecutionEngine(self.engine);
            }
            LLVMContextDispose(self.ctx);
        }
    }
}

fn ir(plan: &Plan) -> String {
    let mut s = String::from(
        "declare {i32,i1} @llvm.sadd.with.overflow.i32(i32,i32)
declare {i32,i1} @llvm.ssub.with.overflow.i32(i32,i32)
define i32 @run(ptr %base) {
entry:
  %count = alloca i32
  store i32 0, ptr %count\n",
    );
    for i in 0..plan.regs.len() {
        writeln!(
            s,
            "  %p{i} = getelementptr i32, ptr %base, i32 {i}
  %v{i} = alloca i32
  %init{i} = load i32, ptr %p{i}
  store i32 %init{i}, ptr %v{i}"
        )
        .unwrap();
    }
    s.push_str("  br label %head\nhead:\n");
    let mut labels = vec![false; plan.ops.len() + 1];
    for &op in &plan.ops {
        if let Some(i) = op.label() {
            labels[i] = true;
        }
    }
    let mut jumped = false;
    for (i, &op) in plan.ops.iter().enumerate() {
        if labels[i] {
            if !jumped {
                writeln!(s, "  br label %join{i}").unwrap();
            }
            writeln!(s, "join{i}:").unwrap();
        }
        jumped = false;
        match op {
            Op::Set(d, x) => writeln!(s, "  store i32 {x}, ptr %v{d}").unwrap(),
            Op::Mov(d, a) => writeln!(
                s,
                "  %x{i} = load i32, ptr %v{a}
  store i32 %x{i}, ptr %v{d}"
            )
            .unwrap(),
            Op::Jump(t) => {
                writeln!(s, "  br label %join{t}").unwrap();
                jumped = true;
            }
            Op::Branch { a, b, lt, target } => {
                let pred = if lt { "slt" } else { "sge" };
                let dest = match target {
                    Target::Done => "done".to_owned(),
                    Target::Local(t) => format!("join{t}"),
                    Target::Side(id) => format!("side{id}"),
                };
                writeln!(
                    s,
                    "  %x{i} = load i32, ptr %v{a}
  %y{i} = load i32, ptr %v{b}
  %stop{i} = icmp {pred} i32 %x{i}, %y{i}
  br i1 %stop{i}, label %{dest}, label %body{i}"
                )
                .unwrap();
                if let Target::Side(id) = target {
                    let tag = (id as i32 + 1) * SIDE_UNIT;
                    writeln!(
                        s,
                        "side{id}:
  %partial{i} = load i32, ptr %count
  %tagged{i} = or i32 %partial{i}, {tag}
  store i32 %tagged{i}, ptr %count
  br label %done"
                    )
                    .unwrap();
                }
                writeln!(s, "body{i}:").unwrap();
            }
            Op::Add(d, a, _) | Op::Sub(d, a, _) | Op::Step(d, a, _) => {
                let kind = if matches!(op, Op::Sub(..)) {
                    "ssub"
                } else {
                    "sadd"
                };
                let rhs = match op {
                    Op::Add(_, _, b) | Op::Sub(_, _, b) => {
                        writeln!(s, "  %y{i} = load i32, ptr %v{b}").unwrap();
                        format!("%y{i}")
                    }
                    Op::Step(_, _, n) => n.to_string(),
                    _ => unreachable!(),
                };
                writeln!(
                    s,
                    "  %x{i} = load i32, ptr %v{a}
  %pair{i} = call {{i32,i1}} @llvm.{kind}.with.overflow.i32(i32 %x{i}, i32 {rhs})
  %bad{i} = extractvalue {{i32,i1}} %pair{i}, 1
  br i1 %bad{i}, label %fail, label %ok{i}
ok{i}:
  %value{i} = extractvalue {{i32,i1}} %pair{i}, 0
  store i32 %value{i}, ptr %v{d}"
                )
                .unwrap();
            }
        }
    }
    let end = plan.ops.len();
    if labels[end] {
        if !jumped {
            writeln!(s, "  br label %join{end}").unwrap();
        }
        writeln!(s, "join{end}:").unwrap();
    }
    writeln!(
        s,
        "  %n = load i32, ptr %count
  %next = add i32 %n, 1
  store i32 %next, ptr %count
  %more = icmp ult i32 %next, {LIMIT}
  br i1 %more, label %head, label %done
fail:
  ret i32 -1
done:"
    )
    .unwrap();
    for i in 0..plan.regs.len() {
        writeln!(
            s,
            "  %out{i} = load i32, ptr %v{i}
  store i32 %out{i}, ptr %p{i}"
        )
        .unwrap();
    }
    s.push_str("  %result = load i32, ptr %count\n  ret i32 %result\n}\n");
    s
}

pub(super) fn compile(plan: &Plan) -> Option<Compiled> {
    compile_ir(&ir(plan))
}

pub(super) fn compile_ir(text: &str) -> Option<Compiled> {
    static INIT: Once = Once::new();
    // SAFETY: the C parser consumes a copy of the input. Each compilation
    // has its own context. Only verified modules reach the pass pipeline.
    unsafe {
        INIT.call_once(|| {
            LLVMLinkInMCJIT();
            LLVMInitializeX86TargetInfo();
            LLVMInitializeX86Target();
            LLVMInitializeX86TargetMC();
            LLVMInitializeX86AsmPrinter();
        });
        let mut c = Compiled {
            entry: std::ptr::null(),
            engine: null_mut(),
            ctx: LLVMContextCreate(),
        };
        let buf = LLVMCreateMemoryBufferWithMemoryRangeCopy(
            text.as_ptr().cast(),
            text.len(),
            c"wustite".as_ptr(),
        );
        let mut module = null_mut();
        let mut err = null_mut();
        if LLVMParseIRInContext(c.ctx, buf, &mut module, &mut err) != 0 {
            LLVMDisposeMessage(err);
            return None;
        }
        // LLVMReturnStatusAction = 2.
        if LLVMVerifyModule(module, 2, null_mut()) != 0 {
            LLVMDisposeModule(module);
            return None;
        }
        let options = LLVMCreatePassBuilderOptions();
        let error = LLVMRunPasses(module, c"default<O2>".as_ptr(), null_mut(), options);
        LLVMDisposePassBuilderOptions(options);
        if !error.is_null() {
            LLVMConsumeError(error);
            LLVMDisposeModule(module);
            return None;
        }
        // EngineBuilder takes ownership of the module, including on failure.
        if LLVMCreateJITCompilerForModule(&mut c.engine, module, 2, &mut err) != 0 {
            LLVMDisposeMessage(err);
            return None;
        }
        c.entry = LLVMGetFunctionAddress(c.engine, c"run".as_ptr()) as *const u8;
        (!c.entry.is_null()).then_some(c)
    }
}
