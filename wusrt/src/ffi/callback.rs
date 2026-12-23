//! libffi closures for synchronous, same-thread calls. A nested native call
//! temporarily replaces the current frame; JS never sees the raw Context.
use super::{Kind, error, narrow};
use boa_engine::{Context, JsBigInt, JsError, JsObject, JsResult, JsValue};
use libffi::{low, middle::Cif, raw};
use std::{
    cell::Cell,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};

struct Frame {
    ctx: *mut Context,
    exception: Option<JsError>,
}

thread_local! {
    static ACTIVE:Cell<*mut Frame>=const {Cell::new(ptr::null_mut())};
    static IN_CALLBACK:Cell<bool>=const {Cell::new(false)};
}

struct Restore(*mut Frame, bool);
impl Drop for Restore {
    fn drop(&mut self) {
        ACTIVE.set(self.0);
        IN_CALLBACK.set(self.1);
    }
}

pub(super) fn check_release() -> JsResult<()> {
    if IN_CALLBACK.get() {
        return Err(error("cannot release FFI resources during a callback"));
    }
    Ok(())
}

pub(super) fn scope(
    ctx: &mut Context,
    call: impl FnOnce() -> JsResult<JsValue>,
) -> JsResult<JsValue> {
    let mut frame = Frame {
        ctx,
        exception: None,
    };
    let guard = Restore(ACTIVE.replace(&raw mut frame), IN_CALLBACK.get());
    let result = call();
    drop(guard);
    frame.exception.map_or(result, Err)
}

pub(super) struct Callback {
    closure: *mut low::ffi_closure,
    cif: Cif,
    function: JsObject,
    inputs: Vec<Kind>,
    output: Kind,
    thread: std::thread::ThreadId,
}

impl Drop for Callback {
    fn drop(&mut self) {
        // SAFETY: this allocation belongs to this binding alone. Native code
        // must stop using the address before unregistering or closing the library.
        unsafe { low::closure_free(self.closure) }
    }
}

impl Callback {
    pub(super) fn new(
        def: &(Vec<String>, String),
        function: &JsValue,
    ) -> JsResult<(usize, Box<Self>)> {
        let function = function
            .as_callable()
            .ok_or_else(|| error("expected a callback function"))?;
        let inputs = def
            .0
            .iter()
            .map(|t| Kind::parse(t))
            .collect::<JsResult<Vec<_>>>()?;
        let output = Kind::parse(&def.1)?;
        if inputs.len() > 128
            || inputs
                .iter()
                .any(|k| matches!(k, Kind::Void | Kind::Buffer | Kind::CString))
            || matches!(output, Kind::Buffer | Kind::CString)
        {
            return Err(error(
                "invalid callback signature; use pointer for native memory",
            ));
        }
        let cif = Cif::new(inputs.iter().map(|k| k.ty()), output.ty());
        let (closure, code) = low::closure_alloc();
        if closure.is_null() {
            return Err(error("could not allocate FFI closure"));
        }
        let mut binding = Box::new(Self {
            closure,
            cif,
            function,
            inputs,
            output,
            thread: std::thread::current().id(),
        });
        let data = ptr::from_mut(&mut *binding).cast();
        // SAFETY: the Box keeps userdata and its CIF at a stable address for
        // the lifetime of the executable closure. The trampoline uses that CIF.
        let status = unsafe {
            raw::ffi_prep_closure_loc(
                closure,
                binding.cif.as_raw_ptr(),
                Some(trampoline),
                data,
                code.0,
            )
        };
        if status != raw::ffi_status_FFI_OK {
            return Err(error("invalid FFI closure"));
        }
        Ok((code.0 as usize, binding))
    }

    unsafe fn invoke(
        &self,
        ctx: &mut Context,
        args: *mut *mut c_void,
        out: *mut c_void,
    ) -> JsResult<()> {
        let mut values = Vec::with_capacity(self.inputs.len());
        for (i, kind) in self.inputs.iter().enumerate() {
            // SAFETY: libffi provides one aligned argument slot per CIF input.
            let value = unsafe {
                let p = *args.add(i);
                match kind {
                    Kind::I8 => p.cast::<i8>().read().into(),
                    Kind::U8 => p.cast::<u8>().read().into(),
                    Kind::I16 => p.cast::<i16>().read().into(),
                    Kind::U16 => p.cast::<u16>().read().into(),
                    Kind::I32 => p.cast::<i32>().read().into(),
                    Kind::U32 => p.cast::<u32>().read().into(),
                    Kind::I64 => JsBigInt::from(p.cast::<i64>().read()).into(),
                    Kind::U64 => JsBigInt::from(p.cast::<u64>().read()).into(),
                    Kind::Isize => JsBigInt::from(p.cast::<isize>().read() as i64).into(),
                    Kind::Ptr | Kind::Usize => {
                        JsBigInt::from(p.cast::<usize>().read() as u64).into()
                    }
                    Kind::Bool => (p.cast::<u8>().read() != 0).into(),
                    Kind::F32 => p.cast::<f32>().read().into(),
                    Kind::F64 => p.cast::<f64>().read().into(),
                    _ => unreachable!(),
                }
            };
            values.push(value);
        }
        let v = self.function.call(&JsValue::undefined(), &values, ctx)?;
        // SAFETY: libffi widens narrow integer results to a machine word.
        unsafe {
            match self.output {
                Kind::Void => {}
                Kind::I8 => out.cast::<isize>().write(narrow::<i8>(&v)?.into()),
                Kind::U8 => out.cast::<usize>().write(narrow::<u8>(&v)?.into()),
                Kind::I16 => out.cast::<isize>().write(narrow::<i16>(&v)?.into()),
                Kind::U16 => out.cast::<usize>().write(narrow::<u16>(&v)?.into()),
                Kind::I32 => out
                    .cast::<low::ffi_sarg>()
                    .write(low::ffi_sarg::from(narrow::<i32>(&v)?)),
                Kind::U32 => out
                    .cast::<low::ffi_arg>()
                    .write(low::ffi_arg::from(narrow::<u32>(&v)?)),
                Kind::I64 => out.cast::<i64>().write(narrow(&v)?),
                Kind::U64 => out.cast::<u64>().write(narrow(&v)?),
                Kind::Isize => out.cast::<isize>().write(narrow(&v)?),
                Kind::Ptr | Kind::Usize => out.cast::<usize>().write(narrow(&v)?),
                Kind::Bool => out.cast::<usize>().write(usize::from(
                    v.as_boolean()
                        .ok_or_else(|| error("expected boolean callback result"))?,
                )),
                Kind::F32 => {
                    #[allow(clippy::cast_possible_truncation, reason = "C float return type")]
                    let value = v.as_number().ok_or_else(|| error("expected number"))? as f32;
                    out.cast::<f32>().write(value);
                }
                Kind::F64 => out
                    .cast::<f64>()
                    .write(v.as_number().ok_or_else(|| error("expected number"))?),
                _ => unreachable!(),
            }
        }
        Ok(())
    }
}

unsafe extern "C" fn trampoline(
    cif: *mut low::ffi_cif,
    out: *mut c_void,
    args: *mut *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: libffi supplies the prepared CIF and adequate return storage.
    // Default to zero on a rejected callback; no unwind may cross the ABI.
    unsafe {
        let ty = (*cif).rtype;
        if (*ty).type_ != raw::FFI_TYPE_VOID {
            out.write_bytes(0, (*ty).size);
        }
    }
    let active = ACTIVE.replace(ptr::null_mut());
    if active.is_null() {
        return;
    }
    let _guard = Restore(active, IN_CALLBACK.replace(true));
    // SAFETY: only a synchronous call on the VM thread installs this frame.
    // Remove it during reentry so a second call needs its own scope.
    let frame = unsafe { &mut *active };
    if frame.exception.is_some() {
        return;
    }
    // SAFETY: caller guarantees the closure is still registered. No access to
    // the JS function is allowed on other threads.
    let binding = unsafe { &*data.cast::<Callback>() };
    if binding.thread != std::thread::current().id() {
        return;
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: scope suspends all access to ctx until the native call returns.
        unsafe { binding.invoke(&mut *frame.ctx, args, out) }
    }));
    frame.exception = match result {
        Ok(value) => value.err(),
        Err(_) => Some(error("native callback panicked")),
    };
}
