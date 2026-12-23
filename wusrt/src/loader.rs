use boa_engine::{
    Context, JsNativeError, JsResult, Module, Source,
    module::{ModuleLoader, ModuleRequest, Referrer},
};
use oxc_resolver::{ResolveOptions, Resolver};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

pub(super) struct Loader {
    resolver: Resolver,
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
    pub(super) fn new() -> Self {
        let resolver = Resolver::new(ResolveOptions {
            condition_names: vec!["node".into(), "import".into()],
            extensions: vec![".js".into(), ".ts".into(), ".mjs".into(), ".mts".into()],
            ..Default::default()
        });
        Self {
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
        let code = match path.to_str() {
            Some("node:child_process") => include_str!("child_process.js").to_string(),
            Some("node:process") => {
                "export default globalThis.process; export const {argv,env,cwd}=globalThis.process;"
                    .to_string()
            }
            Some("wusrt:opentui") => include_str!("opentui.js").to_string(),
            _ => {
                let text = std::fs::read_to_string(path).map_err(|err| fail(err.to_string()))?;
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
        if !request.attributes().is_empty() {
            return Err(boa_engine::js_error!(TypeError: "import attributes are not supported"));
        }
        let spec = request.specifier().to_std_string_escaped();
        let path = match spec.as_str() {
            "node:child_process" | "node:process" | "wusrt:opentui" => PathBuf::from(&spec),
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
                    let adapter = PathBuf::from("wusrt:opentui");
                    if !self.cache.borrow().contains_key(&adapter) {
                        use std::io::Write as _;
                        drop(writeln!(
                            std::io::stderr(),
                            "wrt: using the built-in text adapter for @opentui/core 0.9.17"
                        ));
                    }
                    adapter
                } else {
                    resolved.into_path_buf()
                }
            }
        };
        Ok(path)
    }
}
