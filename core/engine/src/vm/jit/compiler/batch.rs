//! Guarded batches for dense records. Plans own only register and constant
//! indices. The VM retains ownership of the heap and all live references.
mod emit;
mod lower;
mod typed;
use super::x64::Page;
use crate::{
    Context, JsObject, JsValue,
    builtins::array::Array,
    object::IndexedProperties,
    vm::{Constant, LoopStats, jit::structure_map::Operation as Op},
};
use boa_ast::scope::BindingLocatorScope;

const BATCH: i32 = 1024;
const MAX_FIELDS: usize = 4;

#[derive(Clone, Copy)]
enum Field {
    Index,
    Constant(i32),
    Add(i32),
    Mul(i32),
}

impl Field {
    fn fits(self, i: i32) -> bool {
        match self {
            Self::Add(k) => i.checked_add(k).is_some(),
            Self::Mul(k) => i.checked_mul(k).is_some() && !(k < 0 && i == 0),
            _ => true,
        }
    }
}

enum Sum {
    Register(u32),
    Binding(u32),
}

enum Body {
    Typed {
        sum: Sum,
        kind: super::number::Kind,
    },
    Create {
        bound: u32,
        layout: usize,
        fields: Vec<Field>,
    },
    Reduce {
        sum: Sum,
        fields: Vec<(Op, u32)>,
    },
}

pub(in crate::vm::jit) struct Plan {
    stride: i32,
    index: u32,
    base: u32,
    body: Body,
}

impl Plan {
    pub(super) fn compile(&self, tier: usize) -> Option<Page> {
        match tier {
            0 => super::snakedance::batch(self),
            #[cfg(feature = "jit-graviton")]
            1 => super::graviton::batch(self),
            #[cfg(feature = "jit-inferno")]
            2 => super::inferno::batch(self),
            _ => None,
        }
    }

    pub(super) fn run(
        &self,
        page: &Page,
        tier: usize,
        ctx: &mut Context,
        stats: &mut LoopStats,
    ) -> Option<u32> {
        let start = ctx
            .vm
            .get_register(self.index as usize)
            .as_i32()?
            .checked_add(self.stride)?;
        if start < 0 {
            return None;
        }
        let base = ctx.vm.get_register(self.base as usize).as_object()?;
        let lanes = 1_i32 << tier;
        let count = |end: i32| (end - start).clamp(0, BATCH) / lanes * lanes;
        let n = match &self.body {
            Body::Typed { .. } => {
                let n = self.typed(ctx, page, &base, start, lanes)?;
                if n == 0 {
                    return Some(0);
                }
                stats.native_typed_reads[tier] += n as u64;
                n
            }
            Body::Create {
                bound,
                layout,
                fields,
            } => {
                let n = count(ctx.vm.get_register(*bound as usize).as_i32()?.max(0));
                if n == 0 {
                    return Some(0);
                }
                if !fields
                    .iter()
                    .all(|f| f.fits(start) && f.fits(start + n - 1))
                {
                    return None;
                }
                create(ctx, page, &base, *layout, fields.len(), start, n)?;
                stats.native_records[tier] += n as u64;
                n
            }
            Body::Reduce { sum, fields } => {
                if !base.is_array() {
                    return None;
                }
                let obj = base.try_borrow().ok()?;
                let props = obj.properties();
                let IndexedProperties::DenseElement(rows) = props.indexed_properties()? else {
                    return None;
                };
                let end = i32::try_from(rows.len()).ok()?;
                if props.storage.first()?.as_i32()? != end {
                    return None;
                }
                let n = count(end);
                if n == 0 {
                    return Some(0);
                }
                let initial = sum.read(ctx)?;
                let out = reduce(
                    ctx,
                    page,
                    &rows[start as usize..(start + n) as usize],
                    fields,
                    initial,
                )?;
                sum.store(ctx, out)?;
                stats.native_record_reads[tier] += n as u64;
                n
            }
        };
        // Resume just before the step, including for the final loop test.
        ctx.vm
            .set_register(self.index as usize, (start + (n - 1) * self.stride).into());
        let frame = ctx.vm.frame_mut();
        frame.loop_iteration_count = frame.loop_iteration_count.wrapping_add(n as u64);
        Some(n as u32)
    }
}

impl Sum {
    fn read(&self, ctx: &Context) -> Option<f64> {
        match self {
            Self::Register(r) => ctx.vm.get_register(*r as usize).as_number(),
            Self::Binding(b) => {
                let frame = ctx.vm.frame();
                let global = frame.realm.environment();
                let env = frame.environments.current_declarative_ref(global)?;
                let locator = frame.code_block.bindings.get(*b as usize)?;
                if env.with()
                    || env.poisoned()
                    || locator.scope() != BindingLocatorScope::GlobalDeclarative
                {
                    return None;
                }
                global.get(locator.binding_index())?.as_number()
            }
        }
    }
    fn store(&self, ctx: &mut Context, value: f64) -> Option<()> {
        match self {
            Self::Register(r) => ctx.vm.set_register(*r as usize, value.into()),
            Self::Binding(b) => {
                let frame = ctx.vm.frame();
                let locator = frame.code_block.bindings.get(*b as usize)?;
                frame
                    .realm
                    .environment()
                    .set(locator.binding_index(), value.into());
            }
        }
        Some(())
    }
}

type CreateEntry = unsafe extern "C" fn(*const *mut JsValue, i32, i32);
fn create(
    ctx: &Context,
    page: &Page,
    base: &JsObject,
    layout: usize,
    width: usize,
    start: i32,
    n: i32,
) -> Option<()> {
    ctx.check_runtime_limits().ok()?;
    if ctx.vm.stack.stack.len().checked_add(3)? >= ctx.vm.runtime_limits.stack_size_limit() {
        return None;
    }
    let proto = ctx.intrinsics().constructors().array().prototype();
    let push = proto
        .try_borrow()
        .ok()?
        .properties()
        .get(&crate::js_string!("push").into())?
        .value()?
        .as_object()?;
    if !JsObject::equals(&push, &ctx.intrinsics().objects().array_push().into())
        || !JsObject::equals(&base.prototype()?, &proto)
    {
        return None;
    }
    // Guard writable length, template, dense prefix and inherited setters
    // both before allocation and at publication.
    Array::dense_stack(base, Some(&[]), ctx)?;
    let Constant::ObjectLiteral(layout) = ctx.vm.frame().code_block.constants.get(layout)? else {
        return None;
    };
    let template = layout.template(ctx);
    let rows: Vec<_> = (0..n)
        .map(|_| template.create_record((0..width).map(|_| JsValue::new(0))))
        .collect();
    {
        let mut guards: Vec<_> = rows.iter().map(JsObject::borrow_mut).collect();
        let pointers: Vec<_> = guards
            .iter_mut()
            .map(|o| o.properties_mut().storage.as_mut_ptr())
            .collect();

        // SAFETY: the creation emitter stores only the low i32 of each
        // pre-tagged slot. All rows are fresh, rooted, exclusively borrowed
        // and width slots long. No calls or GC occur inside the kernel.
        unsafe {
            std::mem::transmute::<*const u8, CreateEntry>(page.as_ptr())(
                pointers.as_ptr(),
                n,
                start,
            );
        }
    }
    let values: Vec<_> = rows.into_iter().map(JsValue::from).collect();
    Array::dense_stack(base, Some(&values), ctx)?;
    Some(())
}

type ReduceEntry = unsafe extern "C" fn(*const *const JsValue, usize, *const u32, f64) -> f64;
fn reduce(
    ctx: &Context,
    page: &Page,
    rows: &[JsValue],
    fields: &[(Op, u32)],
    sum: f64,
) -> Option<f64> {
    let objects: Vec<_> = rows.iter().map(JsValue::as_object).collect::<Option<_>>()?;
    let guards: Vec<_> = objects
        .iter()
        .map(|o| o.try_borrow().ok())
        .collect::<Option<_>>()?;
    let shape = guards.first()?.shape();
    if !shape.is_shared() {
        return None;
    }
    let mut slots = [0u32; MAX_FIELDS];
    for (dst, (_, ic)) in slots.iter_mut().zip(fields) {
        let name = ctx.vm.frame().code_block.ic.get(*ic as usize)?.name.clone();
        let slot = shape.lookup(&name.into())?;
        if slot.attributes.is_accessor_descriptor() {
            return None;
        }
        *dst = slot.index;
    }
    let mut pointers = Vec::with_capacity(rows.len());
    for (o, row) in objects.iter().zip(&guards) {
        if !o.is_ordinary()
            || !row.shape().is_shared()
            || row.shape().to_addr_usize() != shape.to_addr_usize()
        {
            return None;
        }
        let data = &row.properties().storage;
        for &slot in &slots[..fields.len()] {
            if !matches!(
                data.get(slot as usize)?.variant(),
                crate::value::JsVariant::Integer32(_)
            ) {
                return None;
            }
        }
        pointers.push(data.as_ptr());
    }

    // SAFETY: all indexed slots have been checked on every borrowed row.
    // The kernel reads only i32 payloads, in order, and cannot re-enter JS.
    Some(unsafe {
        std::mem::transmute::<*const u8, ReduceEntry>(page.as_ptr())(
            pointers.as_ptr(),
            rows.len(),
            slots.as_ptr(),
            sum,
        )
    })
}
