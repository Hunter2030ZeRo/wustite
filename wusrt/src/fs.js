((sync, asyncIO, moduleHost) => {
  const constants = Object.freeze({ F_OK: 0, R_OK: 4, W_OK: 2, X_OK: 1 });
  const type = Symbol("file type");
  class Dirent {
    constructor(name, parentPath, kind) {
      this.name = name;
      this.parentPath = parentPath;
      this[type] = kind;
    }
  }
  class Stats {
    constructor({ kind, ...fields }) {
      this[type] = kind;
      Object.assign(this, fields);
      for (const field of ["atime", "mtime", "ctime", "birthtime"])
        this[field] = new Date(this[field + "Ms"]);
    }
  }
  for (const kind of [
    "File",
    "Directory",
    "SymbolicLink",
    "Socket",
    "FIFO",
    "BlockDevice",
    "CharacterDevice",
  ]) {
    const test = function () {
      return this[type] === kind;
    };
    for (const cls of [Stats, Dirent])
      Object.defineProperty(cls.prototype, "is" + kind, { value: test });
  }
  function filename(path) {
    if (path instanceof URL) path = moduleHost("path", path.href);
    if (Buffer.isBuffer(path)) path = path.toString();
    if (typeof path !== "string" || path.includes("\0"))
      throw TypeError("expected a path without NUL bytes");
    return path;
  }
  function mode(n, def) {
    if (n === undefined) return def;
    if (typeof n === "string" && /^[0-7]+$/.test(n)) n = parseInt(n, 8);
    if (!Number.isInteger(n) || n < 0 || n > 0o7777) throw RangeError("invalid mode");
    return n;
  }
  function prepare(op, path, second, third) {
    path = filename(path);
    let options = second,
      data;
    const opts = {};
    if (op === "rename" || op === "copyFile") {
      opts.dest = filename(second);
      if (op === "copyFile" && third) throw TypeError("copyFile flags are unsupported");
      options = undefined;
    } else if (op === "access") {
      if (second !== undefined && (!Number.isInteger(second) || second < 0 || second > 7))
        throw RangeError("invalid access mode");
      opts.mode = second ?? 0;
      options = undefined;
    } else if (op === "writeFile" || op === "appendFile") {
      options = third;
      const encoding = typeof options === "string" ? options : options?.encoding;
      const bytes = typeof second === "string" ? Buffer.from(second, encoding) : second;
      if (!ArrayBuffer.isView(bytes)) throw TypeError("expected text or an ArrayBuffer view");
      data = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
      opts.flag = options?.flag ?? (op === "appendFile" ? "a" : "w");
      opts.flush = !!options?.flush;
      opts.mode = mode(options?.mode, 0o666);
    } else if (op === "mkdir") {
      opts.mode = mode(typeof options === "object" ? options?.mode : options, 0o777);
      opts.recursive = !!options?.recursive;
    } else if (op === "rm") {
      if (
        (options?.recursive !== undefined && typeof options.recursive !== "boolean") ||
        (options?.force !== undefined && typeof options.force !== "boolean")
      )
        throw TypeError("invalid rm options");
      opts.recursive = options?.recursive === true;
      opts.force = options?.force === true;
    } else if (op === "readdir") {
      if (options?.recursive) throw TypeError("recursive readdir is unsupported");
      opts.withFileTypes = !!options?.withFileTypes;
    } else if (op === "stat" || op === "lstat") {
      if (options?.bigint) throw TypeError("BigInt stats are unsupported");
      opts.throwIfNoEntry = options?.throwIfNoEntry !== false;
    } else if (op === "readFile" && options?.flag && options.flag !== "r")
      throw TypeError("unsupported readFile flag");
    if (["readFile", "readdir", "readlink", "realpath"].includes(op)) {
      opts.encoding = typeof options === "string" ? options : options?.encoding;
      if (opts.encoding && opts.encoding !== "buffer" && !Buffer.isEncoding(opts.encoding))
        throw TypeError("invalid encoding");
    }
    return [op, path, opts, data];
  }
  function finish([op, path, opts], result) {
    if (result?.code) {
      if (result.code === "ENOENT" && (opts.force || opts.throwIfNoEntry === false))
        return undefined;
      const syscall =
        { readFile: "open", writeFile: "open", appendFile: "open", readdir: "scandir" }[op] ?? op;
      const err = Object.assign(
        Error(result.code + ": " + result.message + ", " + syscall + " '" + path + "'"),
        { code: result.code, errno: result.errno, path, syscall },
      );
      if (opts.dest !== undefined) err.dest = opts.dest;
      throw err;
    }
    const asName = (text) =>
      opts.encoding === "buffer"
        ? Buffer.from(text)
        : opts.encoding
          ? Buffer.from(text).toString(opts.encoding)
          : text;
    switch (op) {
      case "stat":
      case "lstat":
        return new Stats(result);
      case "readFile": {
        const buf = Buffer.from(result.buffer, result.byteOffset, result.byteLength);
        return opts.encoding && opts.encoding !== "buffer" ? buf.toString(opts.encoding) : buf;
      }
      case "readlink":
      case "realpath":
        return asName(result);
      case "readdir":
        return result.map(([name, kind]) =>
          opts.withFileTypes ? new Dirent(asName(name), path, kind) : asName(name),
        );
      default:
        return result;
    }
  }
  const promises = { constants };
  const fs = { ...constants, constants, promises, Stats, Dirent };
  for (const op of [
    "readFile",
    "writeFile",
    "appendFile",
    "access",
    "stat",
    "lstat",
    "readdir",
    "readlink",
    "realpath",
    "mkdir",
    "rename",
    "copyFile",
    "unlink",
    "rmdir",
    "rm",
  ]) {
    fs[op + "Sync"] = (...args) => {
      const req = prepare(op, ...args);
      return finish(req, sync(...req));
    };
    promises[op] = async (...args) => {
      const req = prepare(op, ...args);
      return finish(req, await asyncIO(...req));
    };
    fs[op] = (...args) => {
      const callback = args.pop();
      if (typeof callback !== "function") throw TypeError("expected a callback");
      promises[op](...args).then(
        (value) => (value === undefined ? callback(null) : callback(null, value)),
        (err) => callback(err),
      );
    };
  }
  fs.existsSync = (path) => {
    try {
      fs.accessSync(path);
      return true;
    } catch {
      return false;
    }
  };
  fs.realpathSync.native = fs.realpathSync;
  fs.realpath.native = fs.realpath;
  __builtins.set("fs", fs);
  __builtins.set("fs/promises", promises);
})(__wusrtFS, __wusrtFSAsync, __wusrtModule);
