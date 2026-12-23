//! Filesystem and compilation boundary for synchronous `CommonJS`. The JS
//! cache holds module records so exports and cycles remain GC-visible.
use crate::loader::Loader;
use boa_engine::{
    Context, JsError, JsNativeError, JsResult, JsValue, NativeFunction, Source, js_string,
};
use cow_utils::CowUtils as _;
use oxc_ast::ast::{AssignmentTarget, Expression, ObjectPropertyKind, PropertyKey, Statement};
use oxc_resolver::ModuleType;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
use url::Url;

pub(super) fn install(
    ctx: &mut Context,
) -> JsResult<std::collections::HashMap<String, Vec<String>>> {
    ctx.register_global_builtin_callable(
        js_string!("__wusrtModule"),
        3,
        NativeFunction::from_fn_ptr(call),
    )?;
    ctx.eval(Source::from_bytes("globalThis.__builtins = new Map()"))?;
    ctx.eval(Source::from_bytes(include_str!("buffer.js")))?;
    ctx.eval(Source::from_bytes(include_str!("util.js")))?;
    ctx.eval(Source::from_bytes(include_str!("console.js")))?;
    ctx.eval(Source::from_bytes(include_str!("os.js")))?;
    ctx.eval(Source::from_bytes(include_str!("path.js")))?;
    ctx.eval(Source::from_bytes(include_str!("events.js")))?;
    ctx.eval(Source::from_bytes(include_str!("stream.js")))?;
    crate::terminal::install(ctx)?;
    ctx.eval(Source::from_bytes(include_str!("child_process.js")))?;
    crate::crypto::install(ctx)?;
    crate::fs::install(ctx)?;
    let manifest = ctx.eval(Source::from_bytes(include_str!("modules.js")))?;
    serde_json::from_str(&manifest.to_string(ctx)?.to_std_string_escaped())
        .map_err(JsError::from_rust)
}

fn fail(msg: impl Into<String>) -> JsError {
    JsNativeError::typ().with_message(msg.into()).into()
}

pub(super) fn file_path(spec: &str) -> JsResult<PathBuf> {
    let url = Url::parse(spec).map_err(JsError::from_rust)?;
    let lower = url.path().cow_to_ascii_lowercase();
    if lower.contains("%2f") || (cfg!(windows) && lower.contains("%5c")) {
        return Err(fail("encoded path separator in file URL"));
    }
    url.to_file_path()
        .map_err(|()| fail("expected a local file URL"))
}

fn call(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let arg = |n: usize| {
        args.get(n)
            .and_then(JsValue::as_string)
            .ok_or_else(|| fail("expected a string module argument"))?
            .to_std_string()
            .map_err(JsError::from_rust)
    };
    let loader = ctx
        .downcast_module_loader::<Loader>()
        .ok_or_else(|| fail("module loader unavailable"))?;
    let name = arg(1)?;
    let path = Path::new(&name);
    let text = match arg(0)?.as_str() {
        "path" => file_path(&name)?.display().to_string(),
        "url" => Url::from_file_path(std::path::absolute(path).map_err(JsError::from_rust)?)
            .map_err(|()| fail("invalid path"))?
            .to_string(),
        "absolute" => return Ok(path.is_absolute().into()),
        "dirname" => path.parent().unwrap_or(path).display().to_string(),
        "resolve" => {
            let spec = arg(2)?;
            let base = std::path::absolute(path).map_err(JsError::from_rust)?;
            loader
                .require
                .resolve(base, &spec)
                .map_err(|e| fail(e.to_string()))?
                .path()
                .display()
                .to_string()
        }
        "compile" => {
            let text = read(path)?;
            if path.extension().is_some_and(|e| e == "json") {
                return Ok(js_string!(text).into());
            }
            if !is_commonjs(&loader, path, &text)? {
                return Ok(JsValue::null());
            }
            let body =
                format!("(function(exports,require,module,__filename,__dirname){{\n{text}\n}})");
            return ctx.eval(Source::from_bytes(&body).with_path(path));
        }
        _ => return Err(fail("unknown module operation")),
    };
    Ok(js_string!(text).into())
}

pub(super) fn read(path: &Path) -> JsResult<String> {
    let mut text =
        std::fs::read_to_string(path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    if text.starts_with("#!") && path.extension().is_none_or(|e| e != "json") {
        text.replace_range(..2, "//");
    }
    Ok(text)
}

pub(super) fn is_commonjs(loader: &Loader, path: &Path, text: &str) -> JsResult<bool> {
    match path.extension().and_then(|x| x.to_str()) {
        Some("cjs" | "json") | None => Ok(true),
        Some("js") => {
            let base = path.parent().ok_or_else(|| fail("missing module parent"))?;
            let resolved = loader
                .require
                .resolve(base, &path.to_string_lossy())
                .map_err(|e| fail(e.to_string()))?;
            match resolved.module_type() {
                Some(ModuleType::CommonJs) => Ok(true),
                Some(ModuleType::Module) => Ok(false),
                _ => {
                    let alloc = oxc_allocator::Allocator::default();
                    let parsed =
                        oxc_parser::Parser::new(&alloc, text, oxc_span::SourceType::unambiguous())
                            .parse();
                    Ok(!parsed.program.source_type.is_module() && parsed.diagnostics.is_empty())
                }
            }
        }
        _ => Ok(false),
    }
}

// Snapshot common top-level named exports for ESM linking without executing
// arbitrary code at resolution time. The default export is always authoritative.
pub(super) fn bridge(path: &Path, text: &str, entry: bool) -> String {
    use std::fmt::Write as _;
    let file = serde_json::json!(path.to_string_lossy());
    let mut code =
        format!("const c=globalThis.__wusrtModules.load({file},null,{entry});export default c;\n");
    if entry || path.extension().is_some_and(|e| e == "json") {
        return code;
    }
    let alloc = oxc_allocator::Allocator::default();
    let parsed = oxc_parser::Parser::new(&alloc, text, oxc_span::SourceType::cjs()).parse();
    let mut names = BTreeSet::new();
    for item in &parsed.program.body {
        let Statement::ExpressionStatement(stmt) = item else {
            continue;
        };
        let Expression::AssignmentExpression(assign) = &stmt.expression else {
            continue;
        };
        let AssignmentTarget::StaticMemberExpression(member) = &assign.left else {
            continue;
        };
        let key = member.property.name.as_str();
        if member.object.is_specific_id("exports")
            || matches!(&member.object,Expression::StaticMemberExpression(o) if o.object.is_specific_id("module") && o.property.name=="exports")
        {
            names.insert(key);
        } else if member.object.is_specific_id("module")
            && key == "exports"
            && let Expression::ObjectExpression(obj) = &assign.right
        {
            for prop in &obj.properties {
                if let ObjectPropertyKind::ObjectProperty(prop) = prop
                    && !prop.computed
                    && let PropertyKey::StaticIdentifier(id) = &prop.key
                {
                    names.insert(id.name.as_str());
                }
            }
        }
    }
    for (i, name) in names.into_iter().filter(|n| *n != "default").enumerate() {
        // The name comes from an IdentifierName AST node, never raw source.
        writeln!(code, "const e{i}=c?.{name};export {{e{i} as {name}}};").unwrap();
    }
    code
}
