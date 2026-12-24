//! `WusRT` runs JavaScript modules in Wustite. The host owns child process handles.
mod commonjs;
mod crypto;
mod fetch;
mod ffi;
mod fs;
mod host;
mod loader;
mod os;
mod process;
mod terminal;

use boa_engine::{
    Context, JsError, JsResult, JsValue, NativeFunction, Source, builtins::promise::PromiseState,
    js_string, property::Attribute,
};
use boa_runtime::extensions::{ConsoleExtension, FetchExtension};
use clap::{Parser, Subcommand};
use loader::Loader;
use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
    rc::Rc,
};

#[derive(Parser)]
#[command(name = "wrt", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    #[command(about = "Run a JavaScript or TypeScript module with local user privileges")]
    Run {
        /// Disable the runtime's native FFI APIs for this invocation.
        #[arg(long, conflicts_with = "allow_ffi")]
        deny_ffi: bool,
        // Compatibility with older scripts. FFI is enabled by default.
        #[arg(long, hide = true)]
        allow_ffi: bool,
        /// Entry module.
        file: PathBuf,
        /// Arguments passed to the application.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

fn main() -> ExitCode {
    // Take inventory before the executor, TLS or any other service owns FDs.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android"))]
    if std::env::var_os("NODE_CHANNEL_FD").is_some() {
        // SAFETY: this is the first action in main, before we open any files
        // or start threads. Only descriptors inherited at exec are eligible.
        if let Err(err) = unsafe { command_fds::inherited::init_inherited_fds() } {
            drop(writeln!(io::stderr(), "wrt: cannot initialize IPC: {err}"));
            return ExitCode::FAILURE;
        }
    }
    let Cli {
        command:
            Action::Run {
                file,
                args,
                deny_ffi,
                ..
            },
    } = Cli::parse();
    match run(&file, args, !deny_ffi) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            drop(writeln!(io::stderr(), "wrt: {err}"));
            ExitCode::FAILURE
        }
    }
}

fn run(
    file: &std::path::Path,
    arguments: Vec<String>,
    allow_ffi: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| "cannot install TLS provider")?;
    let file = file
        .canonicalize()
        .map_err(|err| format!("{}: {err}", file.display()))?;
    let loader = Rc::new(Loader::new(file.clone()));
    let executor = Rc::new(boa_engine::job::SimpleJobExecutor::new());
    let mut context = Context::builder()
        .job_executor(executor)
        .module_loader(loader.clone())
        .build()?;
    let mut argv = vec![
        std::env::current_exe()?.display().to_string(),
        file.display().to_string(),
    ];
    argv.extend(arguments);
    let result = execute(&mut context, &loader, &file, &argv, allow_ffi);
    // Reap any remaining children even if the entry module threw.
    drop(context.remove_data::<host::Host>());
    result.map_err(|err| err.into_erased(&mut context).into())
}

fn execute(
    ctx: &mut Context,
    loader: &Loader,
    file: &std::path::Path,
    argv: &[String],
    allow_ffi: bool,
) -> JsResult<()> {
    let http = fetch::Http::new()?;
    ctx.insert_data(http.runtime.handle().clone());
    boa_runtime::register(
        (ConsoleExtension::default(), FetchExtension(http)),
        None,
        ctx,
    )?;
    ctx.insert_data(host::Host::default());
    ctx.register_global_builtin_callable(
        js_string!("__wusrt"),
        2,
        NativeFunction::from_fn_ptr(host::call),
    )?;
    let values = JsValue::from_json(&serde_json::json!(argv), ctx)?;
    ctx.register_global_property(js_string!("__argv"), values, Attribute::CONFIGURABLE)?;
    ctx.eval(Source::from_bytes(include_str!("bootstrap.js")))?;
    ffi::install(ctx, allow_ffi)?;
    loader.install_builtins(ctx)?;
    let module = loader.load(file, ctx)?;
    let promise = module.load_link_evaluate(ctx);
    // A rejected entry must not keep polling child processes.
    let stop = NativeFunction::from_fn_ptr(|_, _, ctx| {
        if let Some(executor) = ctx.downcast_job_executor::<boa_engine::job::SimpleJobExecutor>() {
            executor
                .get_cancellation_token()
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(JsValue::undefined())
    })
    .to_js_function(ctx.realm());
    promise.catch(stop, ctx)?;
    ctx.downcast_job_executor::<boa_engine::job::SimpleJobExecutor>()
        .expect("WusRT installs a simple job executor")
        .run_jobs_with_idle_sleep(ctx, std::time::Duration::from_millis(8))?;
    match promise.state() {
        PromiseState::Fulfilled(_) => Ok(()),
        PromiseState::Pending => Err(
            boa_engine::js_error!(TypeError: "module evaluation ended with an unresolved promise"),
        ),
        PromiseState::Rejected(err) => Err(JsError::from_opaque(err)),
    }
}
