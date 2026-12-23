//! Synchronous C ABI for trusted scripts. A signature is an unsafe assertion
//! made by the caller. Only registered synchronous closures may reenter JS.
mod callback;
use boa_engine::{
    Context, JsBigInt, JsError, JsNativeError, JsResult, JsValue, NativeFunction, Source,
    builtins::array_buffer::ArrayBuffer,
    js_string,
    object::WeakJsObject,
    object::builtins::{JsArrayBuffer, JsDataView, JsTypedArray},
};
use libffi::middle::{Arg, Cif, CodePtr, Type};
use libloading::Library;
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    ffi::{CStr, CString, c_void},
    rc::Rc,
};

fn error(text: impl Into<String>) -> JsError {
    JsNativeError::typ().with_message(text.into()).into()
}
fn string(value: &JsValue) -> JsResult<String> {
    value
        .as_string()
        .ok_or_else(|| error("expected a string"))?
        .to_std_string()
        .map_err(JsError::from_rust)
}

#[derive(Clone, Copy)]
enum Kind {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Isize,
    Usize,
    F32,
    F64,
    Bool,
    Ptr,
    Buffer,
    CString,
    Void,
}
impl Kind {
    fn parse(name: &str) -> JsResult<Self> {
        Ok(match name {
            "i8" | "int8" | "int8_t" | "char" => Self::I8,
            "u8" | "uint8" | "uint8_t" => Self::U8,
            "i16" | "int16" | "int16_t" | "short" => Self::I16,
            "u16" | "uint16" | "uint16_t" => Self::U16,
            "i32" | "int32" | "int32_t" | "int" => Self::I32,
            "u32" | "uint32" | "uint32_t" | "uint" => Self::U32,
            "i64" | "int64" | "int64_t" => Self::I64,
            "u64" | "uint64" | "uint64_t" => Self::U64,
            "usize" | "size_t" => Self::Usize,
            "isize" | "ssize_t" => Self::Isize,
            "f32" | "float32" | "float" => Self::F32,
            "f64" | "float64" | "double" => Self::F64,
            "bool" => Self::Bool,
            "pointer" | "ptr" => Self::Ptr,
            "buffer" | "arraybuffer" => Self::Buffer,
            "cstring" | "string" => Self::CString,
            "void" => Self::Void,
            _ => return Err(error(format!("unsupported FFI type {name}"))),
        })
    }
    // Default argument promotions in the ellipsis portion of a C prototype.
    fn promoted(self) -> Self {
        match self {
            Self::I8 | Self::U8 | Self::I16 | Self::U16 | Self::Bool => Self::I32,
            Self::F32 => Self::F64,
            other => other,
        }
    }

    fn ty(self) -> Type {
        match self {
            Self::I8 => Type::i8(),
            Self::U8 | Self::Bool => Type::u8(),
            Self::I16 => Type::i16(),
            Self::U16 => Type::u16(),
            Self::I32 => Type::i32(),
            Self::U32 => Type::u32(),
            Self::I64 => Type::i64(),
            Self::U64 => Type::u64(),
            Self::Isize => Type::isize(),
            Self::Usize => Type::usize(),
            Self::F32 => Type::f32(),
            Self::F64 => Type::f64(),
            Self::Ptr | Self::Buffer | Self::CString => Type::pointer(),
            Self::Void => Type::void(),
        }
    }
}

// Keep each argument in storage with exactly its C representation.
enum Slot {
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    Isize(isize),
    Usize(usize),
    F32(f32),
    F64(f64),
    Ptr(*mut c_void),
}
impl Slot {
    fn promoted(self) -> Self {
        match self {
            Self::I8(v) => Self::I32(v.into()),
            Self::U8(v) => Self::I32(v.into()),
            Self::I16(v) => Self::I32(v.into()),
            Self::U16(v) => Self::I32(v.into()),
            Self::F32(v) => Self::F64(v.into()),
            other => other,
        }
    }

    fn arg(&self) -> Arg<'_> {
        match self {
            Self::I8(v) => Arg::new(v),
            Self::U8(v) => Arg::new(v),
            Self::I16(v) => Arg::new(v),
            Self::U16(v) => Arg::new(v),
            Self::I32(v) => Arg::new(v),
            Self::U32(v) => Arg::new(v),
            Self::I64(v) => Arg::new(v),
            Self::U64(v) => Arg::new(v),
            Self::Isize(v) => Arg::new(v),
            Self::Usize(v) => Arg::new(v),
            Self::F32(v) => Arg::new(v),
            Self::F64(v) => Arg::new(v),
            Self::Ptr(v) => Arg::new(v),
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "fractional and unsafe integers are rejected before conversion"
)]
fn integer(value: &JsValue) -> JsResult<i128> {
    if let Some(v) = value.as_bigint() {
        return Ok(v.to_i128());
    }
    let n = value
        .as_number()
        .ok_or_else(|| error("expected integer or BigInt"))?;
    if n.fract() != 0. || n.abs() > 9_007_199_254_740_991. {
        return Err(error("expected safe integer or BigInt"));
    }
    Ok(n as i128)
}
fn narrow<T: TryFrom<i128>>(v: &JsValue) -> JsResult<T> {
    T::try_from(integer(v)?).map_err(|_| error("FFI integer out of range"))
}

struct Symbol {
    code: CodePtr,
    cif: Cif,
    inputs: Vec<Kind>,
    output: Kind,
    fixed: usize,
}
struct Handle {
    library: Library,
    symbols: RefCell<Vec<Rc<Symbol>>>,
    callbacks: RefCell<HashMap<usize, Box<callback::Callback>>>,
}
#[derive(Default)]
struct Registry {
    next: u32,
    handles: HashMap<u32, Rc<Handle>>,
    // Raw pointers do not root their buffers. A zero-copy view promotes a
    // live matching owner to a strong traced reference in the engine.
    buffers: BTreeMap<usize, WeakJsObject<ArrayBuffer>>,
}

type Signature = (String, Vec<String>, String, Option<usize>);

impl Handle {
    fn open(path: &str) -> JsResult<Self> {
        // SAFETY: --allow-ffi explicitly trusts the selected library, including
        // its initializers and destructors. Symbols cannot outlive this handle.
        let library = unsafe { Library::new(path) }.map_err(JsError::from_rust)?;
        Ok(Self {
            library,
            symbols: RefCell::default(),
            callbacks: RefCell::default(),
        })
    }

    fn lookup(&self, name: &str) -> JsResult<CodePtr> {
        if name.is_empty() || name.contains('\0') {
            return Err(error("invalid FFI symbol name"));
        }
        // SAFETY: resolve an opaque address. Invocation holds the owning handle.
        let address = unsafe {
            *self
                .library
                .get::<*mut c_void>(name.as_bytes())
                .map_err(JsError::from_rust)?
        };
        if address.is_null() {
            return Err(error("null FFI symbol"));
        }
        Ok(CodePtr(address))
    }

    fn bind(&self, (name, params, ret, variadic): Signature) -> JsResult<usize> {
        let inputs = params
            .iter()
            .map(|s| Kind::parse(s))
            .collect::<JsResult<Vec<_>>>()?;
        let output = Kind::parse(&ret)?;
        let fixed = variadic.unwrap_or(inputs.len());
        if inputs.len() > 128
            || variadic == Some(0)
            || fixed > inputs.len()
            || inputs.iter().any(|k| matches!(k, Kind::Void))
            || matches!(output, Kind::Buffer)
        {
            return Err(error(format!("invalid FFI signature for {name}")));
        }
        let code = self.lookup(&name)?;
        let types = inputs
            .iter()
            .enumerate()
            .map(|(i, &k)| if i < fixed { k.ty() } else { k.promoted().ty() });
        let cif = if variadic.is_some() {
            Cif::new_variadic(types, fixed, output.ty())
        } else {
            Cif::new(types, output.ty())
        };
        let mut symbols = self.symbols.borrow_mut();
        let index = symbols.len();
        symbols.push(Rc::new(Symbol {
            code,
            cif,
            inputs,
            output,
            fixed,
        }));
        Ok(index)
    }
}

fn buffer_index(
    v: &JsValue,
    buffers: &mut Vec<JsArrayBuffer>,
    ctx: &mut Context,
) -> JsResult<(usize, usize)> {
    let obj = v
        .as_object()
        .ok_or_else(|| error("expected an ArrayBuffer or view"))?;
    let backing = |v: JsValue| {
        JsArrayBuffer::from_object(v.as_object().ok_or_else(|| error("invalid view"))?)
    };
    let (buf, offset) = if let Ok(array) = JsTypedArray::from_object(obj.clone()) {
        (backing(array.buffer(ctx)?)?, array.byte_offset(ctx)?)
    } else if let Ok(view) = JsDataView::from_object(obj.clone()) {
        (
            backing(view.buffer(ctx)?)?,
            usize::try_from(view.byte_offset(ctx)?).map_err(JsError::from_rust)?,
        )
    } else {
        (JsArrayBuffer::from_object(obj)?, 0)
    };
    let index = buffers
        .iter()
        .position(|x| boa_engine::JsObject::equals(x, &buf))
        .unwrap_or_else(|| {
            buffers.push(buf);
            buffers.len() - 1
        });
    Ok((index, offset))
}

impl Symbol {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "an explicit C float parameter requests rounding to f32"
    )]
    fn invoke(&self, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
        if args.len() != self.inputs.len() {
            return Err(error("wrong number of FFI arguments"));
        }
        let mut values = Vec::with_capacity(args.len());
        let mut strings = Vec::new();
        let mut buffers = Vec::<JsArrayBuffer>::new();
        let mut patches = Vec::new();
        for (&kind, v) in self.inputs.iter().zip(args) {
            let float = || v.as_number().ok_or_else(|| error("expected Number"));
            let slot = match kind {
                Kind::I8 => Slot::I8(narrow(v)?),
                Kind::U8 => Slot::U8(narrow(v)?),
                Kind::I16 => Slot::I16(narrow(v)?),
                Kind::U16 => Slot::U16(narrow(v)?),
                Kind::I32 => Slot::I32(narrow(v)?),
                Kind::U32 => Slot::U32(narrow(v)?),
                Kind::I64 => Slot::I64(narrow(v)?),
                Kind::U64 => Slot::U64(narrow(v)?),
                Kind::Isize => Slot::Isize(narrow(v)?),
                Kind::Usize => Slot::Usize(narrow(v)?),
                Kind::F32 => Slot::F32(float()? as f32),
                Kind::F64 => Slot::F64(float()?),
                Kind::Bool => Slot::U8(u8::from(
                    v.as_boolean().ok_or_else(|| error("expected boolean"))?,
                )),
                Kind::Ptr | Kind::CString if v.is_null() => Slot::Ptr(std::ptr::null_mut()),
                Kind::CString if v.is_string() => {
                    let s = CString::new(string(v)?).map_err(JsError::from_rust)?;
                    let ptr = s.as_ptr().cast_mut().cast();
                    strings.push(s);
                    Slot::Ptr(ptr)
                }
                Kind::Ptr if !v.is_object() => Slot::Ptr(narrow::<usize>(v)? as *mut c_void),
                Kind::CString => return Err(error("expected string or null")),
                Kind::Ptr | Kind::Buffer => {
                    let (index, offset) = buffer_index(v, &mut buffers, ctx)?;
                    patches.push((values.len(), index, offset));
                    Slot::Ptr(std::ptr::null_mut())
                }
                Kind::Void => return Err(error("invalid void argument")),
            };
            values.push(if values.len() < self.fixed {
                slot
            } else {
                slot.promoted()
            });
        }
        // Distinct external buffers can alias. Never hold two mutable
        // slices simultaneously or borrow across a native callback.
        let bases = buffers
            .iter()
            .map(|buffer| {
                let mut bytes = buffer
                    .data_mut()
                    .ok_or_else(|| error("detached FFI buffer"))?;
                Ok((bytes.as_mut_ptr(), bytes.len()))
            })
            .collect::<JsResult<Vec<_>>>()?;
        for (slot, index, offset) in patches {
            if offset > bases[index].1 {
                return Err(error("FFI view out of range"));
            }
            values[slot] = Slot::Ptr(bases[index].0.wrapping_add(offset).cast());
        }
        // Keep the JS owners rooted but release RefCell guards before any
        // callback. The trusted caller must keep borrowed stores attached and
        // fixed in size until all native users have returned.

        let args = values.iter().map(Slot::arg).collect::<Vec<_>>();
        // SAFETY: slots and result types correspond to this CIF. The trusted
        // script must declare the real ABI, pass valid pointers/lengths, and
        // ensure native code uses the registered same-thread callback ABI.
        callback::scope(ctx, || unsafe {
            Ok(match self.output {
                Kind::I8 => self.cif.call::<i8>(self.code, &args).into(),
                Kind::U8 => self.cif.call::<u8>(self.code, &args).into(),
                Kind::I16 => self.cif.call::<i16>(self.code, &args).into(),
                Kind::U16 => self.cif.call::<u16>(self.code, &args).into(),
                Kind::I32 => self.cif.call::<i32>(self.code, &args).into(),
                Kind::U32 => self.cif.call::<u32>(self.code, &args).into(),
                Kind::I64 => JsBigInt::from(self.cif.call::<i64>(self.code, &args)).into(),
                Kind::U64 => JsBigInt::from(self.cif.call::<u64>(self.code, &args)).into(),
                Kind::Isize => {
                    JsBigInt::from(self.cif.call::<isize>(self.code, &args) as i64).into()
                }
                Kind::Usize => {
                    JsBigInt::from(self.cif.call::<usize>(self.code, &args) as u64).into()
                }
                Kind::Ptr => {
                    JsBigInt::from(self.cif.call::<*mut c_void>(self.code, &args) as u64).into()
                }
                Kind::F32 => self.cif.call::<f32>(self.code, &args).into(),
                Kind::F64 => self.cif.call::<f64>(self.code, &args).into(),
                Kind::Bool => JsValue::from(self.cif.call::<u8>(self.code, &args) != 0),
                Kind::CString => {
                    let p = self.cif.call::<*const std::ffi::c_char>(self.code, &args);
                    if p.is_null() {
                        JsValue::null()
                    } else {
                        js_string!(CStr::from_ptr(p).to_str().map_err(JsError::from_rust)?).into()
                    }
                }
                Kind::Void => {
                    self.cif.call::<()>(self.code, &args);
                    JsValue::undefined()
                }
                Kind::Buffer => unreachable!(),
            })
        })
    }
}

fn memory_buffer(
    registry: &RefCell<Registry>,
    mode: &str,
    addr: usize,
    size: usize,
    ctx: &mut Context,
) -> JsResult<JsValue> {
    if size > isize::MAX as usize || addr.checked_add(size).is_none() || (addr == 0 && size != 0) {
        return Err(error("invalid native memory range"));
    }
    if mode == "view" && size != 0 {
        let ptr = std::ptr::NonNull::new(addr as *mut u8)
            .ok_or_else(|| error("invalid native pointer"))?;
        let owner = registry
            .borrow()
            .buffers
            .range(..=addr)
            .rev()
            .find_map(|(&base, weak)| {
                let buffer = JsArrayBuffer::from(weak.upgrade()?);
                let bytes = buffer.data()?;
                (bytes.as_ptr().addr() == base && addr - base < bytes.len()).then(|| buffer.clone())
            });
        // SAFETY: --allow-ffi places lifetime, initialization, writable
        // extent and synchronization of foreign memory on the caller.
        // For a known JS allocation the engine checks bounds and pins it.
        return Ok(unsafe { JsArrayBuffer::from_external(ptr, size, owner, ctx)? }.into());
    }
    let buffer = JsArrayBuffer::new(size, ctx)?;
    if size != 0 {
        let mut bytes = buffer.data_mut().ok_or_else(|| error("detached buffer"))?;
        // SAFETY: --allow-ffi requires the supplied range to be readable
        // and initialized. The destination is a fresh JS allocation.
        unsafe {
            std::ptr::copy_nonoverlapping(addr as *const u8, bytes.as_mut_ptr(), size);
        };
    }
    Ok(buffer.into())
}

fn dispatch(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let registry = ctx
        .get_data::<Rc<RefCell<Registry>>>()
        .cloned()
        .ok_or_else(|| error("native FFI requires wrt run --allow-ffi"))?;
    let [op, key, rest @ ..] = args else {
        return Err(error("invalid FFI request"));
    };
    let param = || rest.first().ok_or_else(|| error("missing FFI argument"));
    match string(op)?.as_str() {
        "pointer" => {
            let mut buffers = Vec::new();
            let (index, offset) = buffer_index(key, &mut buffers, ctx)?;
            let mut bytes = buffers[index]
                .data_mut()
                .ok_or_else(|| error("detached buffer"))?;
            if offset > bytes.len() {
                return Err(error("invalid offset"));
            }
            let base = bytes.as_mut_ptr();
            let p = base.wrapping_add(offset);
            drop(bytes);
            let buffer = &buffers[index];
            if !buffer.is_external() && buffer.byte_length() != 0 {
                let owners = &mut registry.borrow_mut().buffers;
                if owners.len() >= 256 && owners.len().is_multiple_of(256) {
                    owners.retain(|_, owner| owner.is_upgradable());
                }
                owners.insert(base.addr(), WeakJsObject::new(buffer));
            }
            Ok(JsBigInt::from(p as u64).into())
        }
        mode @ ("copy" | "view") => {
            memory_buffer(&registry, mode, narrow(key)?, narrow(param()?)?, ctx)
        }
        "open" => {
            let handle = Rc::new(Handle::open(&string(key)?)?);
            let mut registry = registry.borrow_mut();
            let id = registry
                .next
                .checked_add(1)
                .ok_or_else(|| error("FFI handle limit"))?;
            registry.next = id;
            registry.handles.insert(id, handle);
            Ok(id.into())
        }
        "close" => {
            callback::check_release()?;
            registry.borrow_mut().handles.remove(&narrow::<u32>(key)?);
            Ok(JsValue::undefined())
        }
        op @ ("call" | "bind" | "address" | "register" | "unregister") => {
            let handle = registry
                .borrow()
                .handles
                .get(&narrow::<u32>(key)?)
                .cloned()
                .ok_or_else(|| error("FFI library is closed"))?;
            let value = param()?;
            if op == "register" {
                let def = serde_json::from_str(&string(value)?).map_err(JsError::from_rust)?;
                let function = rest.get(1).ok_or_else(|| error("missing callback"))?;
                let (ptr, callback) = callback::Callback::new(&def, function)?;
                handle.callbacks.borrow_mut().insert(ptr, callback);
                return Ok(JsBigInt::from(ptr as u64).into());
            }
            if op == "unregister" {
                callback::check_release()?;
                handle
                    .callbacks
                    .borrow_mut()
                    .remove(&narrow::<usize>(value)?)
                    .ok_or_else(|| error("unknown callback"))?;
                return Ok(JsValue::undefined());
            }
            if op == "address" {
                return Ok(JsBigInt::from(handle.lookup(&string(value)?)?.0 as u64).into());
            }
            if op == "bind" {
                let signature =
                    serde_json::from_str(&string(value)?).map_err(JsError::from_rust)?;
                return Ok(handle.bind(signature)?.into());
            }
            let symbol = handle
                .symbols
                .borrow()
                .get(narrow::<usize>(value)?)
                .cloned()
                .ok_or_else(|| error("unknown FFI symbol"))?;
            symbol.invoke(&rest[1..], ctx)
        }
        _ => Err(error("unknown FFI operation")),
    }
}
pub(super) fn install(ctx: &mut Context, enabled: bool) -> JsResult<()> {
    if enabled {
        ctx.insert_data(Rc::new(RefCell::new(Registry::default())));
    }
    ctx.register_global_builtin_callable(
        js_string!("__wusrtFFI"),
        2,
        NativeFunction::from_fn_ptr(dispatch),
    )?;
    ctx.register_global_property(
        js_string!("__wusrtSuffix"),
        js_string!(std::env::consts::DLL_EXTENSION),
        boa_engine::property::Attribute::empty(),
    )?;
    ctx.register_global_property(
        js_string!("__wusrtFFIEnabled"),
        enabled,
        boa_engine::property::Attribute::empty(),
    )?;
    ctx.eval(Source::from_bytes(include_str!("ffi.js")))?;
    Ok(())
}
