use crate::commonjs;
use boa_engine::{
    Context, JsNativeError, JsObject, JsResult, Module, Source, js_string,
    module::{ModuleLoader, ModuleRequest, Referrer},
};
use oxc_resolver::{ResolveOptions, Resolver};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fmt::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
};

pub(super) struct Loader {
    resolver: Resolver,
    pub(super) require: Resolver,
    entry: PathBuf,
    adapters: RefCell<HashSet<PathBuf>>,
    native_images: bool,
    cache: RefCell<HashMap<PathBuf, Module>>,
}

fn transform(path: &Path, source: &str) -> Result<String, String> {
    let allocator = oxc_allocator::Allocator::default();
    let ty = oxc_span::SourceType::from_path(path).map_err(|e| e.to_string())?;
    let parsed = oxc_parser::Parser::new(&allocator, source, ty).parse();
    if let Some(err) = parsed.diagnostics.first() {
        return Err(err.to_string());
    }
    let mut program = parsed.program;
    let semantic = oxc_semantic::SemanticBuilder::new()
        .with_enum_eval(true)
        .build(&program);
    if let Some(err) = semantic.diagnostics.first() {
        return Err(err.to_string());
    }
    let result = oxc_transformer::Transformer::new(
        &allocator,
        path,
        &oxc_transformer::TransformOptions::default(),
    )
    .build_with_scoping(semantic.semantic.into_scoping(), &mut program);
    if let Some(err) = result.diagnostics.first() {
        return Err(err.to_string());
    }
    Ok(oxc_codegen::Codegen::new().build(&program).code)
}

impl Loader {
    pub(super) fn new(entry: PathBuf, allow_ffi: bool) -> Self {
        let resolver = Resolver::new(ResolveOptions {
            condition_names: vec!["node".into(), "import".into()],
            extensions: vec![
                ".js".into(),
                ".ts".into(),
                ".mjs".into(),
                ".mts".into(),
                ".cjs".into(),
                ".json".into(),
            ],
            ..Default::default()
        });
        let require = resolver.clone_with_options(ResolveOptions {
            condition_names: vec!["node".into(), "require".into()],
            extensions: vec![".js".into(), ".json".into(), ".cjs".into()],
            module_type: true,
            ..Default::default()
        });
        Self {
            entry,
            native_images: allow_ffi && cfg!(all(target_os = "linux", target_arch = "x86_64")),
            adapters: RefCell::default(),
            require,
            resolver,
            cache: RefCell::default(),
        }
    }

    pub(super) fn load(&self, path: &Path, ctx: &mut Context) -> JsResult<Module> {
        if let Some(module) = self.cache.borrow().get(path) {
            return Ok(module.clone());
        }
        let fail = |message: String| {
            JsNativeError::typ().with_message(format!("{}: {message}", path.display()))
        };
        let builtin = |id: &str, names: &str| {
            format!(
                "const api=__wusrtModules.load('{id}');export default api;export const {{{names}}}=api;"
            )
        };
        let code = match path.to_str() {
            Some("node:ffi" | "bun:ffi" | "wusrt:ffi") => {
                builtin("node:ffi", "dlopen,FFIType,suffix,enabled")
            }
            Some("node:child_process") => builtin("child_process", "spawn"),
            Some("node:module") => {
                builtin("module", "Module,createRequire,isBuiltin,builtinModules")
            }
            Some("node:url") => builtin("url", "fileURLToPath,pathToFileURL,URL,URLSearchParams"),
            Some("node:process") => builtin("process", "argv,env,cwd"),
            Some("wusrt:opentui") => include_str!("opentui.js").to_string(),
            _ if self.adapters.borrow().contains(path) => {
                let mut adapter = include_str!("opentui.js").to_string();
                if self.native_images {
                    let package = if cfg!(target_env = "musl") {
                        "@opentui/core-linux-x64-musl"
                    } else {
                        "@opentui/core-linux-x64"
                    };
                    writeln!(adapter, "\nimport nativePath from '{package}';").unwrap();
                    adapter.push_str(include_str!("opentui_image.js"));
                }
                adapter
            }
            _ => {
                let text = commonjs::read(path)?;
                if commonjs::is_commonjs(self, path, &text)? {
                    commonjs::bridge(path, &text, path == self.entry)
                } else {
                    match path.extension().and_then(|e| e.to_str()) {
                        Some("ts" | "mts") => transform(path, &text).map_err(fail)?,
                        Some("js" | "mjs") => text,
                        _ => {
                            return Err(fail(
                                "expected an ES module (.js, .mjs, .ts or .mts)".into(),
                            )
                            .into());
                        }
                    }
                }
            }
        };
        let module =
            Module::parse(Source::from_bytes(&code).with_path(path), None, ctx).map_err(|err| {
                JsNativeError::syntax()
                    .with_message(format!("{}: {err}", path.display()))
                    .with_cause(err)
            })?;
        self.cache.borrow_mut().insert(path.into(), module.clone());
        Ok(module)
    }
}

impl ModuleLoader for Loader {
    fn init_import_meta(self: Rc<Self>, meta: &JsObject, module: &Module, ctx: &mut Context) {
        if let Some(path) = module.path()
            && let Ok(url) = url::Url::from_file_path(path)
        {
            for (key, value) in [
                ("url", url.to_string()),
                ("filename", path.display().to_string()),
                (
                    "dirname",
                    path.parent().unwrap_or(path).display().to_string(),
                ),
            ] {
                meta.create_data_property_or_throw(js_string!(key), js_string!(value), ctx)
                    .expect("fresh import.meta");
            }
            meta.create_data_property_or_throw(js_string!("main"), path == self.entry, ctx)
                .expect("fresh import.meta");
        }
    }

    fn load_imported_module(
        self: Rc<Self>,
        referrer: Referrer,
        request: ModuleRequest,
        context: &RefCell<&mut Context>,
    ) -> impl Future<Output = JsResult<Module>> {
        let result = self
            .resolve(&referrer, &request)
            .and_then(|path| self.load(&path, &mut context.borrow_mut()));
        std::future::ready(result)
    }
}
impl Loader {
    fn resolve(&self, referrer: &Referrer, request: &ModuleRequest) -> JsResult<PathBuf> {
        if !request.attributes().is_empty()
            && (request.attributes().len() != 1
                || request.get_attribute("type") != Some(&js_string!("json")))
        {
            return Err(boa_engine::js_error!(TypeError: "import attributes are not supported"));
        }
        let spec = request.specifier().to_std_string_escaped();
        let path = match spec.as_str() {
            "wusrt:opentui" | "node:ffi" | "bun:ffi" | "wusrt:ffi" => PathBuf::from(&spec),
            _ if matches!(
                spec.strip_prefix("node:").unwrap_or(&spec),
                "process" | "module" | "child_process" | "url"
            ) =>
            {
                PathBuf::from(format!(
                    "node:{}",
                    spec.strip_prefix("node:").unwrap_or(&spec)
                ))
            }
            _ if spec.starts_with("file:") => commonjs::file_path(&spec)?
                .canonicalize()
                .map_err(boa_engine::JsError::from_rust)?,
            _ => {
                let parent = referrer
                    .path()
                    .and_then(Path::parent)
                    .ok_or_else(|| JsNativeError::typ().with_message("missing module referrer"))?;
                let resolved = self.resolver.resolve(parent, &spec).map_err(|err| {
                    JsNativeError::typ().with_message(format!(
                        "cannot resolve {spec} from {}: {err}",
                        parent.display()
                    ))
                })?;
                // Only the tested package version has a text adapter. Other packages
                // must keep their own resolution, even when the names look alike.
                if spec == "@opentui/core"
                    && resolved.package_json().is_some_and(|pkg| {
                        pkg.name() == Some("@opentui/core") && pkg.version() == Some("0.9.17")
                    })
                {
                    // Keep the package's real path as the referrer so the native
                    // companion resolves beside it even with nested node_modules.
                    if self
                        .adapters
                        .borrow_mut()
                        .insert(resolved.path().to_path_buf())
                    {
                        use std::io::Write as _;
                        drop(writeln!(
                            std::io::stderr(),
                            "wrt: using the built-in text adapter for @opentui/core 0.9.17"
                        ));
                    }
                }
                resolved.into_path_buf()
            }
        };
        if !request.attributes().is_empty() && path.extension().is_none_or(|ext| ext != "json") {
            return Err(boa_engine::js_error!(TypeError: "expected a JSON module"));
        }
        Ok(path)
    }
}
