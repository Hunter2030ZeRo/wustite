//! Node hash contexts are owned by the corresponding JS object.
use boa_engine::{
    Context, Finalize, JsData, JsObject, JsResult, JsValue, NativeFunction, Source, Trace,
    js_error, js_string,
    object::builtins::{JsArrayBuffer, JsUint8Array},
};
use ring::{
    digest, hmac,
    rand::{SecureRandom as _, SystemRandom},
};
use subtle::ConstantTimeEq as _;

#[derive(Trace, JsData, Finalize)]
struct State(#[unsafe_ignore_trace] Option<Box<Hasher>>);

enum Hasher {
    Digest(digest::Context),
    Mac(hmac::Context),
}

fn token(value: Hasher) -> JsValue {
    JsObject::from_proto_and_data(None, State(Some(Box::new(value)))).into()
}

fn buffer(v: &JsValue) -> JsResult<JsArrayBuffer> {
    JsArrayBuffer::from_object(
        v.as_object()
            .ok_or_else(|| js_error!(TypeError:"expected bytes"))?,
    )
}

fn call(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let [op, first, rest @ ..] = args else {
        return Err(js_error!(TypeError:"missing crypto argument"));
    };
    let op = op
        .as_string()
        .ok_or_else(|| js_error!(TypeError:"expected operation"))?
        .to_std_string_escaped();
    let next = || {
        rest.first()
            .ok_or_else(|| js_error!(TypeError:"missing bytes"))
    };
    let detached = || js_error!(TypeError:"detached buffer");
    match op.as_str() {
        "random" => {
            let arr = buffer(first)?;
            SystemRandom::new()
                .fill(&mut arr.data_mut().ok_or_else(detached)?)
                .map_err(|_| js_error!(Error:"random source unavailable"))?;
            Ok(JsValue::undefined())
        }
        "equal" => {
            let a = buffer(first)?;
            let b = buffer(next()?)?;
            let a = a.data().ok_or_else(detached)?;
            let b = b.data().ok_or_else(detached)?;
            if a.len() != b.len() {
                return Err(js_error!(RangeError:"input lengths differ"));
            }
            Ok(bool::from(a.ct_eq(&b)).into())
        }
        "create" => {
            let name = first
                .as_string()
                .ok_or_else(|| js_error!(TypeError:"expected algorithm name"))?
                .to_std_string_escaped();
            let (alg, mac) = match name.as_str() {
                "sha256" => (&digest::SHA256, hmac::HMAC_SHA256),
                "sha384" => (&digest::SHA384, hmac::HMAC_SHA384),
                "sha512" => (&digest::SHA512, hmac::HMAC_SHA512),
                _ => return Err(js_error!(TypeError:"unsupported hash algorithm")),
            };
            let state = if let Some(key) = rest.first() {
                let bytes = buffer(key)?;
                let key = hmac::Key::new(mac, &bytes.data().ok_or_else(detached)?);
                Hasher::Mac(hmac::Context::with_key(&key))
            } else {
                Hasher::Digest(digest::Context::new(alg))
            };
            Ok(token(state))
        }
        "update" | "copy" | "digest" => {
            let obj = first
                .as_object()
                .ok_or_else(|| js_error!(TypeError:"missing hash object"))?;
            let mut slot = obj
                .downcast_mut::<State>()
                .ok_or_else(|| js_error!(TypeError:"invalid hash object"))?;
            let state = slot
                .0
                .as_deref_mut()
                .ok_or_else(|| js_error!(Error:"Digest already called"))?;
            if op == "copy" {
                let Hasher::Digest(hash) = state else {
                    return Err(js_error!(TypeError:"cannot copy HMAC"));
                };
                return Ok(token(Hasher::Digest(hash.clone())));
            }
            if op == "update" {
                let bytes = buffer(next()?)?;
                let bytes = bytes.data().ok_or_else(detached)?;
                match state {
                    Hasher::Digest(hash) => hash.update(&bytes),
                    Hasher::Mac(mac) => mac.update(&bytes),
                }
                return Ok(JsValue::undefined());
            }
            let state = slot.0.take().expect("checked above");
            drop(slot);
            let bytes = match *state {
                Hasher::Digest(hash) => hash.finish().as_ref().to_vec(),
                Hasher::Mac(mac) => mac.sign().as_ref().to_vec(),
            };
            Ok(JsUint8Array::from_iter(bytes, ctx)?.into())
        }
        _ => Err(js_error!(TypeError:"unknown crypto operation")),
    }
}

pub(super) fn install(ctx: &mut Context) -> JsResult<()> {
    ctx.register_global_builtin_callable(
        js_string!("__wusrtCrypto"),
        2,
        NativeFunction::from_fn_ptr(call),
    )?;
    ctx.eval(Source::from_bytes(include_str!("crypto.js")))?;
    Ok(())
}
