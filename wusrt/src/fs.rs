//! Shared filesystem operations for synchronous calls and Tokio blocking workers.
//! Only owned paths, options and bytes cross the JS thread boundary.
use boa_engine::{
    Context, Finalize, JsData, JsError, JsObject, JsResult, JsValue, NativeFunction, Source, Trace,
    js_string,
    object::builtins::{JsArrayBuffer, JsUint8Array},
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    fs::{self, File, FileType},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::runtime::Handle;

// The VM owns the descriptor. A worker holds a reference for one operation.
// File descriptors supplied as JS numbers never grant access to another file.
#[derive(Trace, JsData, Finalize)]
struct NativeFile(#[unsafe_ignore_trace] Option<Arc<File>>);

struct Request {
    file: Option<Arc<File>>,
    op: String,
    path: PathBuf,
    options: Value,
    bytes: Vec<u8>,
}

enum Output {
    Opened(File),
    Bytes(Vec<u8>),
    Json(Value),
    None,
}

fn kind(ty: FileType) -> &'static str {
    if ty.is_dir() {
        return "Directory";
    }
    if ty.is_file() {
        return "File";
    }
    if ty.is_symlink() {
        return "SymbolicLink";
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if ty.is_fifo() {
            return "FIFO";
        }
        if ty.is_socket() {
            return "Socket";
        }
        if ty.is_char_device() {
            return "CharacterDevice";
        }
        if ty.is_block_device() {
            return "BlockDevice";
        }
    }
    "Unknown"
}

fn stats(m: &fs::Metadata) -> Value {
    let ms = |time: io::Result<std::time::SystemTime>| {
        time.ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0., |t| t.as_secs_f64() * 1000.)
    };
    let mut v = json!({"kind":kind(m.file_type()),"size":m.len(),
        "mtimeMs":ms(m.modified()),"atimeMs":ms(m.accessed()),"birthtimeMs":ms(m.created())});
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        for (k, x) in [
            ("dev", m.dev()),
            ("ino", m.ino()),
            ("nlink", m.nlink()),
            ("rdev", m.rdev()),
            ("mode", m.mode().into()),
            ("uid", m.uid().into()),
            ("gid", m.gid().into()),
            ("blksize", m.blksize()),
            ("blocks", m.blocks()),
        ] {
            v[k] = json!(x);
        }
        v["ctimeMs"] = json!(
            m.ctime()
                .saturating_mul(1000)
                .saturating_add(m.ctime_nsec() / 1_000_000)
        );
    }
    v
}

fn access(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use nix::unistd::{AccessFlags, access};
        let flags = i32::try_from(mode)
            .ok()
            .and_then(AccessFlags::from_bits)
            .ok_or(io::ErrorKind::InvalidInput)?;
        access(path, flags)?;
    }
    #[cfg(not(target_os = "linux"))]
    {
        if mode != 0 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        fs::metadata(path)?;
    }
    Ok(())
}

fn copy_file(path: &Path, dest: &Path, exclusive: bool) -> io::Result<()> {
    let mut source = File::open(path)?;
    let meta = source.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    let mut options = fs::OpenOptions::new();
    options
        .write(true)
        .create(true)
        .create_new(exclusive)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        options.mode(meta.mode() & 0o777);
    }
    let mut target = options.open(dest)?;
    // Compare the opened descriptors before truncation, including hard links.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let other = target.metadata()?;
        if meta.dev() == other.dev() && meta.ino() == other.ino() {
            return Ok(());
        }
    }
    #[cfg(not(unix))]
    if fs::canonicalize(path)? == fs::canonicalize(dest)? {
        return Ok(());
    }
    target.set_len(0)?;
    io::copy(&mut source, &mut target)?;
    Ok(())
}

fn mkdir(path: &Path, mode: u32, recursive: bool) -> io::Result<Output> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, mode);
    let first = recursive
        .then(|| {
            path.ancestors()
                .take_while(|p| !p.as_os_str().is_empty() && !p.exists())
                .last()
        })
        .flatten();
    builder.recursive(recursive).create(path)?;
    Ok(first.map_or(Output::None, |p| Output::Json(json!(p))))
}

fn open(path: &Path, opts: &Value, mode: u32) -> io::Result<File> {
    let flag = opts["flag"].as_str().ok_or(io::ErrorKind::InvalidInput)?;
    if !matches!(
        flag,
        "r" | "r+" | "w" | "w+" | "wx" | "wx+" | "a" | "a+" | "ax" | "ax+"
    ) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut open = fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, mode);
    open.read(flag.starts_with('r') || flag.ends_with('+'))
        .write(flag != "r")
        .create(!flag.starts_with('r'))
        .create_new(flag.contains('x'))
        .append(flag.starts_with('a'))
        .truncate(flag.starts_with('w'))
        .open(path)
}

impl Request {
    fn parse(args: &[JsValue], ctx: &mut Context) -> JsResult<Self> {
        let [op, path, options, data] = args else {
            return Err(boa_engine::js_error!(TypeError: "invalid fs request"));
        };
        let text = |v: &JsValue| {
            v.as_string()
                .ok_or_else(|| boa_engine::js_error!(TypeError: "expected string"))?
                .to_std_string()
                .map_err(JsError::from_rust)
        };
        let bytes = if let Some(obj) = data.as_object() {
            let buf = JsArrayBuffer::from_object(obj)?;
            buf.data()
                .ok_or_else(|| boa_engine::js_error!(TypeError: "detached buffer"))?
                .to_vec()
        } else {
            vec![]
        };
        let op = text(op)?;
        let (file, path) = if let Some(obj) = path.as_object() {
            let mut slot = obj
                .downcast_mut::<NativeFile>()
                .ok_or_else(|| boa_engine::js_error!(TypeError:"invalid file handle"))?;
            let file = if op == "close" {
                slot.0.take()
            } else {
                slot.0.clone()
            };
            (
                Some(file.ok_or_else(|| boa_engine::js_error!(TypeError:"closed file"))?),
                PathBuf::new(),
            )
        } else {
            (None, text(path)?.into())
        };
        Ok(Self {
            file,
            op,
            path,
            options: options.to_json(ctx)?.unwrap_or(Value::Null),
            bytes,
        })
    }

    fn file_op(&self, mut file: &File) -> io::Result<Output> {
        let position = self.options["position"].as_u64();
        match self.op.as_str() {
            "close" => {}
            "sync" => file.sync_all()?,
            "datasync" => file.sync_data()?,
            "truncate" => file.set_len(
                self.options["length"]
                    .as_u64()
                    .ok_or(io::ErrorKind::InvalidInput)?,
            )?,
            "stat" => return Ok(Output::Json(stats(&file.metadata()?))),
            "readFile" => {
                let mut buf = Vec::new();
                file.read_to_end(&mut buf)?;
                return Ok(Output::Bytes(buf));
            }
            "writeFile" => file.write_all(&self.bytes)?,
            "read" => {
                // A read can be short. Bound the scratch space even for large views.
                let len = self.options["length"]
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok())
                    .ok_or(io::ErrorKind::InvalidInput)?;
                let mut buf = vec![0; len.min(1024 * 1024)];
                let n = match position {
                    None => file.read(&mut buf)?,
                    #[cfg(unix)]
                    Some(pos) => std::os::unix::fs::FileExt::read_at(file, &mut buf, pos)?,
                    #[cfg(not(unix))]
                    Some(_) => return Err(io::ErrorKind::Unsupported.into()),
                };
                buf.truncate(n);
                return Ok(Output::Bytes(buf));
            }
            "write" => {
                let count = match position {
                    None => file.write(&self.bytes)?,
                    #[cfg(unix)]
                    Some(pos) => std::os::unix::fs::FileExt::write_at(file, &self.bytes, pos)?,
                    #[cfg(not(unix))]
                    Some(_) => return Err(io::ErrorKind::Unsupported.into()),
                };
                return Ok(Output::Json(json!(count)));
            }
            _ => return Err(io::ErrorKind::Unsupported.into()),
        }
        Ok(Output::None)
    }

    fn run(self) -> io::Result<Output> {
        if let Some(file) = &self.file {
            return self.file_op(file);
        }
        let path = &self.path;
        let opts = &self.options;
        let mode = opts["mode"]
            .as_u64()
            .and_then(|m| u32::try_from(m).ok())
            .unwrap_or_default();
        let recursive = opts["recursive"] == true;
        let dest = || opts["dest"].as_str().ok_or(io::ErrorKind::InvalidInput);
        match self.op.as_str() {
            "readFile" => return fs::read(path).map(Output::Bytes),
            "open" => return open(path, opts, mode).map(Output::Opened),
            "writeFile" | "appendFile" => {
                let mut file = open(path, opts, mode)?;
                file.write_all(&self.bytes)?;
                if opts["flush"] == true {
                    file.sync_all()?;
                }
            }
            "stat" => return Ok(Output::Json(stats(&fs::metadata(path)?))),
            "lstat" => return Ok(Output::Json(stats(&fs::symlink_metadata(path)?))),
            "readdir" => {
                let mut entries = fs::read_dir(path)?
                    .map(|item| {
                        let entry = item?;
                        Ok((
                            entry.file_name().to_string_lossy().into_owned(),
                            kind(entry.file_type()?),
                        ))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                entries.sort_unstable();
                return Ok(Output::Json(json!(entries)));
            }
            "realpath" => return Ok(Output::Json(json!(fs::canonicalize(path)?))),
            "readlink" => return Ok(Output::Json(json!(fs::read_link(path)?))),
            "access" => access(path, mode)?,
            "mkdir" => return mkdir(path, mode, recursive),
            "rename" => fs::rename(path, dest()?)?,
            "copyFile" => {
                copy_file(path, Path::new(dest()?), opts["exclusive"] == true)?;
            }
            "unlink" => fs::remove_file(path)?,
            "rmdir" => fs::remove_dir(path)?,
            "rm" => {
                if fs::symlink_metadata(path)?.is_dir() {
                    if !recursive {
                        return Err(io::ErrorKind::IsADirectory.into());
                    }
                    fs::remove_dir_all(path)?;
                } else {
                    fs::remove_file(path)?;
                }
            }
            _ => return Err(io::ErrorKind::Unsupported.into()),
        }
        Ok(Output::None)
    }
}

fn result(out: io::Result<Output>, ctx: &mut Context) -> JsResult<JsValue> {
    match out {
        Ok(Output::Opened(file)) => {
            #[cfg(unix)]
            let fd = std::os::fd::AsRawFd::as_raw_fd(&file);
            let token = JsObject::from_proto_and_data(None, NativeFile(Some(Arc::new(file))));
            #[cfg(unix)]
            token.set(js_string!("fd"), fd, true, ctx)?;
            Ok(token.into())
        }
        Ok(Output::None) => Ok(JsValue::undefined()),
        Ok(Output::Bytes(bytes)) => Ok(JsUint8Array::from_iter(bytes, ctx)?.into()),
        Ok(Output::Json(data)) => JsValue::from_json(&data, ctx),
        Err(e) => {
            let errno = e.raw_os_error().unwrap_or(0);
            #[cfg(target_os = "linux")]
            let code = match e.raw_os_error() {
                Some(id) => format!("{:?}", nix::errno::Errno::from_raw(id)),
                None if e.kind() == io::ErrorKind::IsADirectory => "EISDIR".into(),
                None => "EINVAL".into(),
            };
            #[cfg(not(target_os = "linux"))]
            let code = match e.kind() {
                io::ErrorKind::NotFound => "ENOENT",
                io::ErrorKind::AlreadyExists => "EEXIST",
                io::ErrorKind::PermissionDenied => "EACCES",
                _ => "EIO",
            };
            JsValue::from_json(
                &json!({"code":code,"errno":-errno,"message":e.to_string()}),
                ctx,
            )
        }
    }
}

async fn worker(_: &JsValue, args: &[JsValue], ctx: &RefCell<&mut Context>) -> JsResult<JsValue> {
    let request = Request::parse(args, &mut ctx.borrow_mut())?;
    let job = ctx
        .borrow()
        .get_data::<Handle>()
        .expect("installed I/O runtime")
        .spawn_blocking(move || request.run());
    let out = job.await.map_err(JsError::from_rust)?;
    result(out, &mut ctx.borrow_mut())
}

pub(super) fn install(ctx: &mut Context) -> JsResult<()> {
    ctx.register_global_builtin_callable(
        js_string!("__wusrtFS"),
        4,
        NativeFunction::from_fn_ptr(|_, args, ctx| {
            let req = Request::parse(args, ctx)?;
            result(req.run(), ctx)
        }),
    )?;
    ctx.register_global_builtin_callable(
        js_string!("__wusrtFSAsync"),
        4,
        NativeFunction::from_async_fn(worker),
    )?;
    ctx.eval(Source::from_bytes(include_str!("fs.js")))?;
    Ok(())
}
