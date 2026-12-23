((host) => {
  const query = (name, args) => host("os." + name, args);
  const info = query("host");
  for (const key of ["pid", "platform", "arch"]) {
    if (process[key] === undefined)
      Object.defineProperty(process, key, { value: info[key], enumerable: true });
  }
  const windows = info.platform === "win32";
  function pid(value) {
    if (!Number.isInteger(value) || value < 0 || value > 2147483647)
      throw new RangeError("invalid pid");
    return value;
  }
  const os = {
    arch: () => info.arch,
    endianness: () => info.endianness,
    platform: () => info.platform,
    availableParallelism: () => query("parallelism"),
    homedir: () => process.env.HOME || query("home"),
    tmpdir() {
      const env = process.env;
      const dir = windows
        ? env.TEMP || env.TMP || "C:\\Windows\\Temp"
        : env.TMPDIR || env.TMP || env.TEMP || "/tmp";
      return dir.length > (windows ? 3 : 1) && dir.endsWith(windows ? "\\" : "/")
        ? dir.slice(0, -1)
        : dir;
    },
    userInfo(options) {
      const result = query("user");
      const encoding = options?.encoding ?? "utf8";
      if (encoding !== "utf8" && encoding !== "utf-8") {
        for (const key of ["username", "homedir", "shell"]) {
          const bytes = new TextEncoder().encode(result[key]);
          if (encoding === "buffer") result[key] = bytes;
          else if (encoding === "hex")
            result[key] = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
          else throw TypeError("unsupported userInfo encoding");
        }
      }
      return result;
    },
    networkInterfaces: () => query("interfaces"),
    getPriority: (id = 0) => query("priority", [pid(id)]),
    setPriority(id, priority) {
      if (arguments.length === 1) {
        priority = id;
        id = 0;
      }
      if (!Number.isInteger(priority) || priority < -20 || priority > 19)
        throw new RangeError("invalid priority");
      query("priority", [pid(id), priority]);
    },
    constants: info.platform === "linux" ? query("constants") : {},
    EOL: windows ? "\r\n" : "\n",
    devNull: windows ? "\\\\.\\nul" : "/dev/null",
  };
  for (const key of ["machine", "type", "hostname", "version", "release"])
    os[key] = () => query("uname")[key];
  for (const key of ["cpus", "uptime", "loadavg", "freemem", "totalmem"])
    os[key] = () => query(key);
  for (const key of [
    "arch",
    "endianness",
    "platform",
    "homedir",
    "tmpdir",
    "hostname",
    "type",
    "version",
    "release",
    "machine",
    "uptime",
    "freemem",
    "totalmem",
  ]) {
    Object.defineProperty(os[key], Symbol.toPrimitive, { value: os[key] });
  }
  __builtins.set("os", os);
})(__wusrt);
