use crate::commonjs;
use boa_engine::{
    Context, JsNativeError, JsObject, JsResult, Module, Source, js_string,
    module::{ModuleLoader, ModuleRequest, Referrer},
};
use oxc_resolver::{ResolveOptions, Resolver};
use std::{
    cell::{OnceCell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

pub(super) struct Loader {
    resolver: Resolver,
    pub(super) require: Resolver,
    entry: PathBuf,
    builtins: OnceCell<HashMap<String, String>>,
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
    pub(super) fn new(entry: PathBuf) -> Self {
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
            builtins: OnceCell::new(),
            require,
            resolver,
            cache: RefCell::default(),
        }
    }

    // Derive ES named exports from the CommonJS registry before user code
    // runs. Bare and node: spellings resolve to the same cache key.
    pub(super) fn install_builtins(&self, ctx: &mut Context) -> JsResult<()> {
        let manifest = commonjs::install(ctx)?;
        let mut sources = HashMap::new();
        for (id, names) in manifest {
            let key = if id.contains(':') {
                id.clone()
            } else {
                format!("node:{id}")
            };
            let names = names.join(",");
            let source = format!(
                "const api=__wusrtModules.load('{id}');\nexport default api;\nexport const {{{names}}}=api;"
            );
            sources.insert(key, source);
        }
        self.builtins
            .set(sources)
            .expect("builtins initialized once");
        Ok(())
    }

    fn builtin(&self, spec: &str) -> Option<&str> {
        let map = self.builtins.get()?;
        if spec.contains(':') {
            map.get_key_value(spec)
        } else {
            map.get_key_value(&format!("node:{spec}"))
                .filter(|(key, _)| key.as_str() != "node:ffi")
        }
        .map(|(key, _)| key.as_str())
    }

    pub(super) fn load(&self, path: &Path, ctx: &mut Context) -> JsResult<Module> {
        if let Some(module) = self.cache.borrow().get(path) {
            return Ok(module.clone());
        }
        let fail = |message: String| {
            JsNativeError::typ().with_message(format!("{}: {message}", path.display()))
        };
        let code = if let Some(source) = path.to_str().and_then(|id| self.builtins.get()?.get(id)) {
            source.clone()
        } else {
            let text = commonjs::read(path)?;
            if commonjs::is_commonjs(self, path, &text)? {
                commonjs::bridge(path, &text, path == self.entry)
            } else {
                match path.extension().and_then(|e| e.to_str()) {
                    Some("ts" | "mts") => transform(path, &text).map_err(fail)?,
                    Some("js" | "mjs") => text,
                    _ => {
                        return Err(
                            fail("expected an ES module (.js, .mjs, .ts or .mts)".into()).into(),
                        );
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
            _ if let Some(key) = self.builtin(&spec) => PathBuf::from(key),
            _ if spec.starts_with("file:") => commonjs::file_path(&spec)?
                .canonicalize()
                .map_err(boa_engine::JsError::from_rust)?,
            _ => {
                let from = referrer
                    .path()
                    .ok_or_else(|| JsNativeError::typ().with_message("missing module referrer"))?;
                if spec.starts_with("node:")
                    || spec.starts_with("bun:")
                    || spec.starts_with("wusrt:")
                {
                    return Err(JsNativeError::typ()
                        .with_message(format!(
                            "unsupported built-in module {spec} imported by {}",
                            from.display()
                        ))
                        .into());
                }
                let parent = from
                    .parent()
                    .ok_or_else(|| JsNativeError::typ().with_message("missing module directory"))?;
                self.resolver
                    .resolve(parent, &spec)
                    .map_err(|err| {
                        JsNativeError::typ().with_message(format!(
                            "cannot resolve {spec} from {}: {err}",
                            from.display()
                        ))
                    })?
                    .into_path_buf()
            }
        };
        if !request.attributes().is_empty() && path.extension().is_none_or(|ext| ext != "json") {
            return Err(boa_engine::js_error!(TypeError: "expected a JSON module"));
        }
        Ok(path)
    }
}
