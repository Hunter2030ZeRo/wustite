//! Dense, read-only array inputs and straight-line numeric callbacks.
//! No receiver, callback, GC address or result escapes into the code cache.
use super::{
    Action, Checks, Context, Executable, Frame, Inst, JsValue, Kind, LIMIT, N, O, Plan,
    TypedArrayKind, V, View,
};
use crate::{
    JsObject,
    builtins::function::OrdinaryFunction,
    object::IndexedProperties,
    vm::jit::structure_map::{Input, Maps},
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
use thin_vec::ThinVec;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArrayOp {
    Map,
    Filter,
    Reduce,
}

pub(crate) enum BatchResult {
    Array(ThinVec<f64>),
    Scalar(f64),
}

// One pair per thread, independent of the number of cached callbacks.
// Both buffers hold only numbers. No JS references or input pointers escape.
struct Scratch {
    converted: Vec<f64>,
    mask: ThinVec<f64>,
}

struct Cached {
    owner: Weak<Maps>,
    op: ArrayOp,
    executable: Executable,
    captures: Vec<u32>,
}
thread_local! {
    static CACHE: RefCell<Vec<Cached>> = const { RefCell::new(Vec::new()) };
    static SCRATCH: RefCell<Scratch> = const { RefCell::new(Scratch {
        converted: Vec::new(),
        mask: ThinVec::new(),
    }) };
}

fn lower(input: Input<'_>, op: ArrayOp, captures: &mut Vec<u32>) -> Option<Plan> {
    let (body, result) = input.leaf_expression()?;
    // r0 = index, r1 = bound, r2 = element, r3 = accumulator.
    let mut ops = vec![
        Inst::Math(O::Inc, 0, 0, 0),
        Inst::Field(1, 0),
        Inst::Unless(1, 0, false, usize::MAX),
        Inst::Index(2, 0, 0),
    ];
    let mut values = [None; 24];
    let mut width = 4;
    for fact in body {
        let dst = width as u8;
        let (reg, src) = match fact.action {
            Action::Define(id) => {
                let def = input.value(id)?;
                let src = match def.origin {
                    V::Argument(0) if op == ArrayOp::Reduce => 3,
                    V::Argument(0) => 2,
                    V::Argument(1) if op == ArrayOp::Reduce => 2,
                    V::Argument(1) => 0,
                    V::Argument(2) if op == ArrayOp::Reduce => 0,
                    V::Binding(index) => {
                        // Slot zero is the loop bound. Store binding indices
                        // only and refresh their values even on cache hits.
                        let field = 1 + captures.len();
                        if field >= super::FIELDS {
                            return None;
                        }
                        captures.push(index);
                        ops.push(Inst::Field(dst, field as u8));
                        width += 1;
                        dst
                    }
                    V::Move(s) => values[s.register as usize]?,
                    V::Integer(_) | V::NumberBits(_) => {
                        let bits = match def.origin {
                            V::Integer(n) => f64::from(n).to_bits(),
                            V::NumberBits(v) => v,
                            _ => unreachable!(),
                        };
                        ops.push(Inst::Set(dst, bits));
                        width += 1;
                        dst
                    }
                    _ => return None,
                };
                (def.register, src)
            }
            Action::Compute(id) => {
                let site = input.operation_site(id)?;
                let a = values[site.lhs.register as usize]?;
                let b = values[site.rhs?.register as usize]?;
                let target = input.value(site.output?)?.register;
                let inst = match site.kind {
                    O::Add | O::Sub | O::Mul | O::Div => Inst::Math(site.kind, dst, a, b),
                    k if op == ArrayOp::Filter && k.is_comparison() && target == result => {
                        Inst::Compare(k, dst, a, b)
                    }
                    _ => return None,
                };
                ops.push(inst);
                width += 1;
                (target, dst)
            }
            _ => return None,
        };
        if width > N {
            return None;
        }
        values[reg as usize] = Some(src);
    }
    let value = values[result as usize]?;
    let mut arrays = vec![(0, Kind::F64)];
    if op == ArrayOp::Reduce {
        ops.push(Inst::Move(3, value));
    } else {
        // A comparison's low lane is exactly 0.0 or 1.0. Store its
        // numeric mask privately, never as a JavaScript Number result.
        arrays.push((0, Kind::Scratch(TypedArrayKind::Float64)));
        ops.push(Inst::StoreIndex(value, 1, 0));
    }
    let checks = ops.iter().map(|&i| Checks::new(i, 0, 0, &arrays)).collect();
    Some(Plan {
        word: None,
        #[cfg(feature = "jit-graviton")]
        facts: super::optimize::LoopFacts::from_ops(&ops, 4, 0, arrays.len()),
        regs: (0..4).collect(),
        checks,
        width,
        arrays,
        ops,
        fields: Vec::new(),
        guard: None,
        math: None,
        text: None,
        concat: None,
        stack: None,
        sink: None,
        bindings: Vec::new(),
        roots: 0,
        tagged: 0,
    })
}

fn compile(fun: &OrdinaryFunction, op: ArrayOp, captures: &mut Vec<u32>) -> Option<Executable> {
    let code = fun.codeblock();
    let local;
    let input = if code.structure_map.full().is_some() {
        code.structure_map().whole()
    } else {
        local = crate::vm::jit::structure_map::local::Decoded::leaf(code)?;
        local.view()
    };
    if input.instructions.len() > 32 {
        return None;
    }
    let plan = lower(input, op, captures)?;
    #[cfg(feature = "jit-inferno")]
    {
        #[cfg(feature = "jit-number-bench")]
        let enabled = Executable::pinned_backend() == "inferno";
        #[cfg(not(feature = "jit-number-bench"))]
        let enabled = true;
        if enabled
            && let Some(page) = super::inferno::number::batch::compile(super::Kernel::new(&plan))
                .and_then(|image| image.install())
        {
            return Some(Executable::Inferno(page));
        }
    }
    #[cfg(feature = "jit-number-bench")]
    {
        Executable::pinned(&plan)
    }
    #[cfg(not(feature = "jit-number-bench"))]
    {
        // For index-dependent callbacks prefer Graviton's checked loop.
        #[cfg(feature = "jit-graviton")]
        if let Some(code) = Executable::upper(&plan, 1) {
            return Some(code);
        }
        #[cfg(feature = "jit-inferno")]
        if let Some(code) = Executable::upper(&plan, 2) {
            return Some(code);
        }
        Some(Executable::SnakeDance(
            super::snakedance::number::compile(super::Kernel::new(&plan))?.install()?,
        ))
    }
}

pub(crate) fn batch(
    ctx: &Context,
    op: ArrayOp,
    array: &JsObject,
    len: u64,
    callback: &JsObject,
    initial: Option<&JsValue>,
) -> Option<BatchResult> {
    if cfg!(feature = "fuzz")
        || ctx.vm.runtime_limits.loop_iteration_limit() != u64::MAX
        || !(128..=LIMIT as u64).contains(&len)
        || !array.is_array()
    {
        return None;
    }
    #[cfg(feature = "inferno-aot")]
    if ctx.inferno_aot_only() {
        return None;
    }
    ctx.check_runtime_limits().ok()?;
    let fun = callback.downcast_ref::<OrdinaryFunction>()?;
    let code = fun.codeblock();
    if !fun.is_ordinary()
        || code.is_class_constructor()
        || !code.handlers.is_empty()
        || code.register_count > 24
        || ctx
            .vm
            .stack
            .stack
            .len()
            .checked_add(6 + code.register_count as usize)?
            >= ctx.vm.runtime_limits.stack_size_limit()
    {
        return None;
    }
    #[cfg(feature = "trace")]
    if ctx.vm.trace || code.traceable() {
        return None;
    }
    let mut frame = Frame {
        limit: len as u32,
        ..Frame::default()
    };
    frame.values[0] = -1.;
    frame.fields[0] = len as f64;
    if op == ArrayOp::Reduce {
        frame.values[3] = initial?.as_number()?;
    }
    let obj = array.try_borrow().ok()?;
    SCRATCH.with(|scratch| {
        let mut scratch = scratch.try_borrow_mut().ok()?;
        let Scratch { converted, mask } = &mut *scratch;
        let input = obj.properties().indexed_properties()?;
        let len = frame.limit as usize;
        let data = match input {
            IndexedProperties::DenseF64(v) if v.len() == len => v.as_slice(),
            IndexedProperties::DenseI32(v) if v.len() == len => {
                converted.clear();
                converted.reserve_exact(len);
                converted.extend(v.iter().copied().map(f64::from));
                converted.as_slice()
            }
            IndexedProperties::DenseElement(v) if v.len() == len => {
                converted.clear();
                converted.reserve_exact(len);
                for x in v {
                    converted.push(x.as_number()?);
                }
                converted.as_slice()
            }
            _ => return None,
        };
        CACHE.with(|cache| {
            let mut cache = cache.try_borrow_mut().ok()?;
            let owner = Rc::downgrade(&code.structure_map);
            let found = cache
                .iter()
                .position(|e| e.op == op && e.owner.ptr_eq(&owner));
            let index = if let Some(i) = found {
                i
            } else {
                let mut captures = Vec::new();
                let executable = compile(&fun, op, &mut captures)?;
                if cache.len() == 8 {
                    cache.remove(0);
                }
                cache.push(Cached {
                    owner,
                    op,
                    executable,
                    captures,
                });
                cache.len() - 1
            };
            let entry = &cache[index];
            for (&binding, field) in entry.captures.iter().zip(&mut frame.fields[1..]) {
                *field = super::inline::capture(&fun, binding)?;
            }
            entry.run(data, mask, &mut frame)
        })
    })
}

impl Cached {
    fn run(
        &self,
        data: &[f64],
        buffer: &mut ThinVec<f64>,
        frame: &mut Frame,
    ) -> Option<BatchResult> {
        let len = data.len();
        frame.views[0] = View {
            data: data.as_ptr().cast(),
            len: len as u64,
        };
        let mut mapped = ThinVec::new();
        if self.op != ArrayOp::Reduce {
            let out: &mut ThinVec<f64> = if self.op == ArrayOp::Map {
                mapped = std::iter::repeat_n(0., len).collect();
                &mut mapped
            } else {
                // A successful kernel overwrites every lane. On a miss,
                // construct a fresh initialized buffer so LLVM can use memset
                // without updating a shared ThinVec length on every push.
                if buffer.len() < len {
                    *buffer = std::iter::repeat_n(0., len).collect();
                }
                buffer
            };
            frame.views[1] = View {
                data: out[..len].as_mut_ptr().cast(),
                len: len as u64,
            };
        }
        // SAFETY: Both views are live and disjoint. The kernel has no calls
        // and can only publish a value after writing the whole batch.
        if unsafe { self.executable.invoke(frame) } != frame.limit as i32 {
            return None;
        }
        match self.op {
            ArrayOp::Reduce => Some(BatchResult::Scalar(frame.values[3])),
            ArrayOp::Map => Some(BatchResult::Array(mapped)),
            ArrayOp::Filter => {
                let mut written = 0;
                let mask = &mut buffer[..len];
                for (i, &x) in data.iter().enumerate() {
                    let keep = mask[i];
                    if keep != 0. && !keep.is_nan() {
                        mask[written] = x;
                        written += 1;
                    }
                }
                // Compare with actual capacity, since a previous call may
                // have used a larger array. A published buffer is never reused.
                let result = if written * 4 <= buffer.capacity() * 3 {
                    ThinVec::from(&buffer[..written])
                } else {
                    buffer.truncate(written);
                    std::mem::take(buffer)
                };
                Some(BatchResult::Array(result))
            }
        }
    }
}

#[cfg(all(test, not(feature = "fuzz")))]
#[test]
fn array_batches_use_compiled_callbacks_and_preserve_fallbacks() {
    use crate::Source;
    let ctx = &mut Context::default();
    let mut eval = |s: &str| ctx.eval(Source::from_bytes(s)).unwrap();
    eval(
        "let a=Array.from({length:1024},(_,i)=>i), twice=x=>x*2+1, above=x=>x>500, sum=(s,x)=>s+x;",
    );
    CACHE.with(|cache| cache.borrow_mut().clear());
    for _ in 0..2 {
        assert_eq!(eval("a.map(twice)[513]").as_i32(), Some(1027));
        assert_eq!(eval("a.filter(above).length").as_i32(), Some(523));
        assert_eq!(eval("a.reduce(sum,1)").as_number(), Some(523_777.));
        CACHE.with(|cache| assert_eq!(cache.borrow().len(), 3));
    }
    assert_eq!(eval("a.map((x,i)=>x+i)[512]").as_number(), Some(1024.));
    assert_eq!(
        eval("let hits=0; a.map(x=>{hits++;return x}); hits").as_i32(),
        Some(1024)
    );
    assert_eq!(
        eval("delete a[600];a.filter(above).length").as_i32(),
        Some(522)
    );
    assert_eq!(eval("a.reduce(sum)").as_number(), Some(523_176.));
    assert!(
        eval("a[600]=600; a[10]='x'; a.map(twice)[10]")
            .as_number()
            .unwrap()
            .is_nan()
    );
}

#[cfg(all(test, not(feature = "fuzz")))]
#[test]
fn batch_results_own_storage_and_respect_species() {
    use crate::Source;
    let ctx = &mut Context::default();
    CACHE.with(|cache| cache.borrow_mut().clear());
    let js = r"
        (() => {
            const a = Array(257).fill(1.25);
            const twice = x => x * 2;
            const m = a.map(twice);
            m[1] = 5;
            if (a[1] !== 1.25 || a.map(twice)[1] !== 2.5) return false;
            const none = a.filter(x => x < 0);
            none.push(8);
            if (none.length !== 1 || none[0] !== 8) return false;
            a[256] = 4.5;
            const one = a.filter(x => x > 4);
            if (one.length !== 1 || one[0] !== 4.5) return false;

            const target = Array(300);
            target[299] = 42;
            a.constructor = { [Symbol.species]: function() { return target } };
            if (a.map(twice) !== target || target[256] !== 9 ||
                target.length !== 300 || target[299] !== 42) return false;
            Object.freeze(target);
            try { a.map(twice) } catch (err) { return err instanceof TypeError }
            return false;
        })()
    ";
    assert_eq!(
        ctx.eval(Source::from_bytes(js)).unwrap().as_boolean(),
        Some(true)
    );
    CACHE.with(|cache| assert_eq!(cache.borrow().len(), 3));
}

#[cfg(all(test, not(feature = "fuzz")))]
#[test]
fn partial_filter_does_not_retain_the_entire_mask() {
    use crate::Source;
    let ctx = &mut Context::default();
    let array = ctx
        .eval(Source::from_bytes("Array(257).fill(1.25).fill(0,0,128)"))
        .unwrap()
        .as_object()
        .unwrap();
    let keep = ctx
        .eval(Source::from_bytes("x=>x>1"))
        .unwrap()
        .as_object()
        .unwrap();
    let Some(BatchResult::Array(result)) = batch(ctx, ArrayOp::Filter, &array, 257, &keep, None)
    else {
        panic!("expected a compiled filter")
    };
    assert_eq!(result.len(), 129);
    assert!(result.capacity() < 257);
    assert!(result.iter().all(|&n| n.to_bits() == 1.25_f64.to_bits()));
}

#[cfg(all(test, not(feature = "fuzz")))]
#[test]
fn batches_reuse_only_private_storage_across_lengths_and_failures() {
    use crate::Source;
    let ctx = &mut Context::default();
    let mut eval = |src: &str| ctx.eval(Source::from_bytes(src)).unwrap();
    let buffers = || {
        SCRATCH.with_borrow(|s| {
            (
                s.converted.as_ptr(),
                s.mask.as_ptr(),
                s.converted.capacity(),
                s.mask.capacity(),
            )
        })
    };
    eval("let nums=Array(1024).fill(1), above=x=>x>1; nums[0]=9; let saved=nums.filter(above)");
    let first = buffers();
    assert!(first.2 >= 1024 && first.3 >= 1024);
    assert_eq!(
        eval("nums[0]=1; nums.filter(above).length").as_i32(),
        Some(0)
    );
    assert_eq!(
        eval("Array(128).fill(7).filter(above)[127]").as_i32(),
        Some(7)
    );
    assert_eq!(first, buffers());
    assert_eq!(
        eval("nums[500]='3'; nums.filter(above)[0]")
            .as_string()
            .unwrap()
            .to_std_string_escaped(),
        "3"
    );
    assert_eq!(eval("nums[500]=2; nums.filter(above)[0]").as_i32(), Some(2));
    assert_eq!(first, buffers());
    assert_eq!(eval("saved[0]").as_i32(), Some(9));
    assert_eq!(
        eval("let full=Array(1024).fill(3).filter(above); full.length").as_i32(),
        Some(1024)
    );
    SCRATCH.with_borrow(|s| assert_eq!(s.mask.capacity(), 0));
    assert_eq!(eval("nums.filter(above); full[500]").as_i32(), Some(3));
}

#[cfg(all(test, not(feature = "fuzz")))]
#[test]
fn cached_array_callbacks_reload_captures_and_replay_conversions() {
    use crate::Source;
    let ctx = &mut Context::default();
    let mut eval = |s: &str| {
        ctx.eval(Source::from_bytes(s))
            .unwrap()
            .as_number()
            .unwrap()
    };
    CACHE.with(|cache| cache.borrow_mut().clear());
    assert_eq!(
        eval(
            "let a=Array(256).fill(4); function make(k){return [x=>x*k,x=>x>k,(n,x)=>n+x*k,v=>k=v]} let [mul,keep,sum,set]=make(3);a.map(mul)[200]"
        ),
        12.
    );
    assert_eq!(eval("a.filter(keep).length"), 256.);
    assert_eq!(eval("a.reduce(sum,1)"), 3073.);
    CACHE.with(|cache| {
        let cache = cache.borrow();
        assert_eq!(cache.len(), 3);
        assert!(cache.iter().all(|e| e.captures.len() == 1));
    });
    assert_eq!(eval("a.map(make(2)[0])[200]"), 8.);
    assert_eq!(eval("set(5);a.map(mul)[200]"), 20.);
    assert_eq!(eval("a.filter(keep).length"), 0.);
    assert_eq!(eval("a.reduce(sum,1)"), 5121.);
    assert_eq!(
        eval("let hits=0; set({valueOf(){hits++;return 2}});a.map(mul)[200]"),
        8.
    );
    assert_eq!(eval("hits"), 256.);
}

#[cfg(all(test, feature = "inferno-aot", not(feature = "fuzz")))]
#[test]
fn aot_only_skips_callback_codegen() {
    use crate::Source;
    CACHE.with(|cache| cache.borrow_mut().clear());
    let ctx = &mut Context::default();
    ctx.enable_inferno_aot_only();
    let v = ctx
        .eval(Source::from_bytes(
            "Array(256).fill(5).map(x=>x+2).filter(x=>x>0).reduce((x,y)=>x+y,0)",
        ))
        .unwrap();
    assert_eq!(v.as_number(), Some(1792.));
    CACHE.with(|cache| assert!(cache.borrow().is_empty()));
}

#[cfg(all(test, feature = "jit-inferno", not(feature = "fuzz")))]
#[test]
fn dense_callbacks_match_scalar_order_at_vector_boundaries() {
    use crate::Source;
    let ctx = &mut Context::default();
    let js = r"
    (function(){
        const vals = [NaN, -0, 0, Infinity, -Infinity, 1, -1, 0.125];
        const fs = [x=>x<0, x=>x<=0, x=>x>0, x=>x>=0, x=>x===0, x=>x!==0, x=>x];
        for (let n of [128,129,130,131,255,257]){
            const a=Array.from({length:n},(_,i)=>vals[i%8]);
            const m=a.map(x=>(x-0)*3/2);
            for(let i=0;i<n;i++)if(!Object.is(m[i],(a[i]-0)*3/2))return false;
            for(const f of fs){
                let j=0;
                const b=a.filter(f);
                for(let i=0;i<n;i++)if(f(a[i])&&!Object.is(a[i],b[j++]))return false;
                if(j!==b.length)return false;
            }
            const nums=Array(n).fill(1);
            nums[0]=1e20; nums[1]=1; nums[2]=-1e20;
            if(nums.reduce((s,x)=>s+x,0)!==n-3)return false;
            if(nums.map((x,i)=>i)[n-1]!==n-1)return false;
        }
        const big=Array(65536).fill(2);
        return big.map(x=>x*2)[65535]===4 && big.reduce((s,x)=>s+x,0)===131072;
    })()
    ";
    assert_eq!(
        ctx.eval(Source::from_bytes(js)).unwrap().as_boolean(),
        Some(true)
    );
}

#[cfg(all(test, feature = "jit-inferno", not(feature = "fuzz")))]
#[test]
fn dense_callback_images_select_full_vectors_only_for_independent_elements() {
    use crate::{
        Source,
        vm::jit::{compiler::x64::isa, structure_map::local::Decoded},
    };
    let ctx = &mut Context::default();
    for (source, op) in [
        ("x => x * 1.5 + 3", ArrayOp::Map),
        ("x => x >= 0", ArrayOp::Filter),
        ("(sum,x) => sum + x", ArrayOp::Reduce),
    ] {
        let callback = ctx
            .eval(Source::from_bytes(source))
            .unwrap()
            .as_object()
            .unwrap();
        let fun = callback.downcast_ref::<OrdinaryFunction>().unwrap();
        let decoded = Decoded::leaf(fun.codeblock()).unwrap();
        let plan = lower(decoded.view(), op, &mut Vec::new()).unwrap();
        let image = super::inferno::number::batch::compile(super::Kernel::new(&plan)).unwrap();
        let wide = op != ArrayOp::Reduce && isa::host() & isa::AVX2 != 0;
        assert_eq!(image.1 & isa::AVX2 != 0, wide);
        assert_eq!(
            image
                .0
                .windows(5)
                .any(|v| v == [0xc5, 0xfd, 0x10, 0x14, 0xc6]),
            wide
        );
        assert_eq!(image.0.windows(3).any(|v| v == [0xc5, 0xf8, 0x77]), wide);
    }
}
