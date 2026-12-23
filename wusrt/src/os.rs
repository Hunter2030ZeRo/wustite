//! Host queries for node:os. Keep volatile measurements out of module initialization.
use serde_json::{Value, json};
use std::{env, io};

pub(super) fn query(op: &str, data: &Value) -> io::Result<Value> {
    Ok(match op {
        "host" => json!({
            "arch": match env::consts::ARCH {"x86_64"=>"x64","x86"=>"ia32","aarch64"=>"arm64","powerpc64"=>"ppc64",a=>a},
            "platform":match env::consts::OS {"macos"=>"darwin","windows"=>"win32",o=>o},
            "endianness":if cfg!(target_endian="little") {"LE"}else{"BE"},
            "pid":std::process::id(),
            "version": env!("CARGO_PKG_VERSION"),
        }),
        "parallelism" => json!(std::thread::available_parallelism()?.get()),
        "home" => json!(env::home_dir().ok_or_else(|| io::Error::other("no home directory"))?),
        #[cfg(target_os = "linux")]
        _ => linux::query(op, data)?,
        #[cfg(not(target_os = "linux"))]
        _ => {
            let _ = data;
            return Err(io::Error::new(io::ErrorKind::Unsupported, op.to_owned()));
        }
    })
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Value, io, json};
    use nix::{
        errno::Errno,
        ifaddrs::getifaddrs,
        libc,
        net::if_::InterfaceFlags,
        sys::{sysinfo::sysinfo, utsname::uname},
        unistd::{SysconfVar, Uid, User, sysconf},
    };
    use std::{collections::HashMap, fs};

    pub(super) fn query(op: &str, data: &Value) -> io::Result<Value> {
        Ok(match op {
            "uname" => {
                let u = uname()?;
                json!({"type":u.sysname().to_string_lossy(),"release":u.release().to_string_lossy(),"version":u.version().to_string_lossy(),"machine":u.machine().to_string_lossy(),"hostname":u.nodename().to_string_lossy()})
            }
            "user" => {
                let u = User::from_uid(Uid::effective())?
                    .ok_or_else(|| io::Error::other("unknown user"))?;
                json!({"uid":u.uid.as_raw(),"gid":u.gid.as_raw(),"username":u.name,"homedir":u.dir,"shell":u.shell})
            }
            "uptime" => json!(
                fs::read_to_string("/proc/uptime")?
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<f64>().ok())
                    .ok_or_else(|| io::Error::other("invalid uptime"))?
            ),
            "loadavg" => json!(sysinfo()?.load_average()),
            "totalmem" => json!(sysinfo()?.ram_total()),
            "freemem" => json!(meminfo("MemAvailable:").unwrap_or(sysinfo()?.ram_unused())),
            "cpus" => cpus()?,
            "interfaces" => interfaces()?,
            "constants" => constants(),
            "priority" => priority(data)?,
            _ => return Err(io::Error::other("unknown OS query")),
        })
    }

    fn meminfo(name: &str) -> Option<u64> {
        fs::read_to_string("/proc/meminfo")
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix(name))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    }

    fn cpus() -> io::Result<Value> {
        let ticks = sysconf(SysconfVar::CLK_TCK)?
            .and_then(|n| u64::try_from(n).ok())
            .filter(|&n| n > 0)
            .ok_or_else(|| io::Error::other("CPU clock unavailable"))?;
        let info = fs::read_to_string("/proc/cpuinfo")?;
        let mut models = HashMap::new();
        for part in info.split("\n\n") {
            let field = |key| {
                part.lines()
                    .filter_map(|s| s.split_once(':'))
                    .find(|(k, _)| k.trim() == key)
                    .map(|(_, v)| v.trim())
            };
            if let Some(id) = field("processor") {
                models.insert(
                    id,
                    (
                        field("model name")
                            .or_else(|| field("Processor"))
                            .unwrap_or("unknown"),
                        field("cpu MHz")
                            .and_then(|v| v.split('.').next()?.parse::<u64>().ok())
                            .unwrap_or(0),
                    ),
                );
            }
        }
        let mut rows = Vec::new();
        for line in fs::read_to_string("/proc/stat")?.lines() {
            let mut fields = line.split_whitespace();
            let Some(id) = fields
                .next()
                .and_then(|s| s.strip_prefix("cpu"))
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let (model, speed) = models.get(id).copied().unwrap_or(("unknown", 0));
            let mut ms = || {
                fields
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0)
                    .saturating_mul(1000)
                    / ticks
            };
            let (user, nice, sys, idle, _wait, irq) = (ms(), ms(), ms(), ms(), ms(), ms());
            rows.push(json!({"model":model,"speed":speed,"times":{"user":user,"nice":nice,"sys":sys,"idle":idle,"irq":irq}}));
        }
        Ok(Value::Array(rows))
    }

    fn interfaces() -> io::Result<Value> {
        let rows: Vec<_> = getifaddrs()?.collect();
        let mut macs = HashMap::new();
        for row in &rows {
            if let Some(bytes) = row.address.as_ref().and_then(|a| a.as_link_addr()?.addr()) {
                macs.insert(
                    &row.interface_name,
                    bytes.map(|b| format!("{b:02x}")).join(":"),
                );
            }
        }
        let mut out = HashMap::<&str, Vec<Value>>::new();
        for row in &rows {
            let (Some(a), Some(mask)) = (&row.address, &row.netmask) else {
                continue;
            };
            if !row.flags.contains(InterfaceFlags::IFF_UP) {
                continue;
            }
            let (address, netmask, family, bits, scope) =
                if let (Some(a), Some(m)) = (a.as_sockaddr_in(), mask.as_sockaddr_in()) {
                    (
                        a.ip().to_string(),
                        m.ip().to_string(),
                        "IPv4",
                        u32::from(m.ip()).count_ones(),
                        None,
                    )
                } else if let (Some(a), Some(m)) = (a.as_sockaddr_in6(), mask.as_sockaddr_in6()) {
                    (
                        a.ip().to_string(),
                        m.ip().to_string(),
                        "IPv6",
                        u128::from(m.ip()).count_ones(),
                        Some(a.scope_id()),
                    )
                } else {
                    continue;
                };
            let mac = macs
                .get(&row.interface_name)
                .map_or("00:00:00:00:00:00", String::as_str);
            let mut item = json!({"address":address,"netmask":netmask,"family":family,"mac":mac,"internal":row.flags.contains(InterfaceFlags::IFF_LOOPBACK),"cidr":format!("{address}/{bits}")});
            if let Some(id) = scope {
                item["scopeid"] = json!(id);
            }
            out.entry(&row.interface_name).or_default().push(item);
        }
        Ok(json!(out))
    }

    fn priority(data: &Value) -> io::Result<Value> {
        let invalid = || io::Error::other("invalid priority arguments");
        let pid = data[0]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .ok_or_else(invalid)?;
        if !data[1].is_null() {
            let p = data[1]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .filter(|n| (-20..=19).contains(n))
                .ok_or_else(invalid)?;
            // SAFETY: validated scalar arguments, kernel checks permissions.
            Errno::result(unsafe { libc::setpriority(libc::PRIO_PROCESS, pid, p) })?;
            return Ok(Value::Null);
        }
        Errno::clear();
        // SAFETY: no pointers. A successful nice value may also be -1.
        let value = unsafe { libc::getpriority(libc::PRIO_PROCESS, pid) };
        if value == -1 && Errno::last_raw() != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(json!(value))
    }

    fn constants() -> Value {
        macro_rules! constants { ($($key:ident),*)=>{std::collections::BTreeMap::from([$( (stringify!($key),libc::$key) ),*])}; }
        let signals = constants!(
            SIGHUP, SIGINT, SIGQUIT, SIGILL, SIGTRAP, SIGABRT, SIGBUS, SIGFPE, SIGKILL, SIGUSR1,
            SIGSEGV, SIGUSR2, SIGPIPE, SIGALRM, SIGTERM, SIGCHLD, SIGCONT, SIGSTOP, SIGTSTP,
            SIGTTIN, SIGTTOU, SIGURG, SIGXCPU, SIGXFSZ, SIGVTALRM, SIGPROF, SIGWINCH, SIGIO,
            SIGSYS
        );
        let errno = constants!(
            EACCES,
            EADDRINUSE,
            EADDRNOTAVAIL,
            EAFNOSUPPORT,
            EAGAIN,
            EALREADY,
            EBADF,
            EBADMSG,
            EBUSY,
            ECANCELED,
            ECHILD,
            ECONNABORTED,
            ECONNREFUSED,
            ECONNRESET,
            EDEADLK,
            EDESTADDRREQ,
            EDOM,
            EEXIST,
            EFAULT,
            EFBIG,
            EHOSTUNREACH,
            EIDRM,
            EILSEQ,
            EINPROGRESS,
            EINTR,
            EINVAL,
            EIO,
            EISCONN,
            EISDIR,
            ELOOP,
            EMFILE,
            EMLINK,
            EMSGSIZE,
            ENAMETOOLONG,
            ENETDOWN,
            ENETRESET,
            ENETUNREACH,
            ENFILE,
            ENOBUFS,
            ENODEV,
            ENOENT,
            ENOEXEC,
            ENOLCK,
            ENOMEM,
            ENOMSG,
            ENOPROTOOPT,
            ENOSPC,
            ENOSYS,
            ENOTCONN,
            ENOTDIR,
            ENOTEMPTY,
            ENOTSOCK,
            ENOTSUP,
            ENOTTY,
            ENXIO,
            EOPNOTSUPP,
            EOVERFLOW,
            EPERM,
            EPIPE,
            EPROTO,
            EPROTONOSUPPORT,
            EPROTOTYPE,
            ERANGE,
            EROFS,
            ESPIPE,
            ESRCH,
            ETIMEDOUT,
            ETXTBSY,
            EWOULDBLOCK,
            EXDEV,
            E2BIG
        );
        let dlopen = constants!(RTLD_LAZY, RTLD_NOW, RTLD_GLOBAL, RTLD_LOCAL);
        json!({"signals":signals,"errno":errno,"dlopen":dlopen,"priority":{"PRIORITY_LOW":19,"PRIORITY_BELOW_NORMAL":10,"PRIORITY_NORMAL":0,"PRIORITY_ABOVE_NORMAL":-7,"PRIORITY_HIGH":-14,"PRIORITY_HIGHEST":-20},"UV_UDP_REUSEADDR":4})
    }
}
