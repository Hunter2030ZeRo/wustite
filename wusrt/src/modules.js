// CommonJS is synchronous. Publish the module record before running its body
// so cycles observe partial exports, and discard a failed initialization.
((host, spawn) => {
  const cache = Object.create(null);
  const builtins = globalThis.__builtins;
  delete globalThis.__builtins;
  let main;
  const fileURLToPath = (value) => host("path", String(value));
  const pathToFileURL = (path) => new URL(host("url", path));
  const dirname = (file) => host("dirname", file);
  const builtin = (name) =>
    builtins.get(name) ?? (/^node:[^:]+$/.test(name) ? builtins.get(name.slice(5)) : undefined);
  const isBuiltin = (name) => typeof name === "string" && builtin(name) !== undefined;

  function resolve(name, parent, options) {
    if (typeof name !== "string" || !name.length) throw new TypeError("Expected a module name");
    if (isBuiltin(name)) return name;
    const paths = options?.paths ?? [dirname(parent.filename)];
    if (!Array.isArray(paths)) throw new TypeError("Expected options.paths to be an array");
    let cause;
    for (const path of paths) {
      try {
        return host("resolve", path, name);
      } catch (error) {
        cause = error;
      }
    }
    const stack = [];
    for (let p = parent; p; p = p.parent) stack.push(p.filename);
    const error = new Error("Cannot find module '" + name + "' from " + parent.filename, { cause });
    error.code = "MODULE_NOT_FOUND";
    error.requireStack = stack;
    throw error;
  }
  function pathsFor(file) {
    const paths = [];
    for (let dir = dirname(file); ; dir = dirname(dir)) {
      if (!dir.endsWith("/node_modules")) paths.push((dir === "/" ? "" : dir) + "/node_modules");
      if (dirname(dir) === dir) return paths;
    }
  }
  function Module(filename, parent = null) {
    this.id = this.filename = filename;
    this.path = dirname(filename);
    this.paths = pathsFor(filename);
    this.exports = {};
    this.loaded = false;
    this.parent = parent;
    this.children = [];
  }
  function localRequire(parent) {
    function require(name) {
      return load(resolve(name, parent), parent);
    }
    require.resolve = (name, options) => resolve(name, parent, options);
    require.resolve.paths = (name) =>
      isBuiltin(name) ? null : name.startsWith(".") ? [parent.path] : parent.paths.slice();
    require.cache = cache;
    Object.defineProperty(require, "main", { get: () => main });
    return require;
  }
  function createRequire(source) {
    const file =
      source instanceof URL || (typeof source === "string" && source.startsWith("file:"))
        ? fileURLToPath(source)
        : source;
    if (typeof file !== "string" || !host("absolute", file))
      throw new TypeError("createRequire expects an absolute path or file URL");
    return localRequire(new Module(file.endsWith("/") ? file + "noop.js" : file));
  }
  Module.prototype.require = function (name) {
    return localRequire(this)(name);
  };

  function load(file, parent = null, entry = false) {
    if (isBuiltin(file)) return builtin(file);
    let mod = cache[file];
    const cached = !!mod;
    if (!cached) {
      mod = cache[file] = new Module(file, parent);
      if (entry) {
        mod.id = ".";
        main = mod;
      }
    }
    if (parent && !parent.children.includes(mod)) parent.children.push(mod);
    if (cached) return mod.exports;
    try {
      const body = host("compile", file);
      if (typeof body === "string") {
        mod.exports = JSON.parse(body);
      } else if (body === null) {
        const error = new Error("Use import() to load ES module " + file);
        error.code = "ERR_REQUIRE_ESM";
        throw error;
      } else {
        body.call(mod.exports, mod.exports, localRequire(mod), mod, file, mod.path);
      }
      mod.loaded = true;
      return mod.exports;
    } catch (error) {
      delete cache[file];
      if (parent) parent.children = parent.children.filter((child) => child !== mod);
      if (main === mod) main = undefined;
      throw error;
    }
  }
  for (const name of ["wusrt:ffi", "node:ffi", "bun:ffi"]) builtins.set(name, WusRT.ffi);
  builtins.set("module", Module);
  builtins.set("process", process);
  builtins.set("child_process", { spawn });
  builtins.set("url", {
    fileURLToPath,
    pathToFileURL,
    URL,
    URLSearchParams: globalThis.URLSearchParams,
  });
  Object.assign(Module, {
    Module,
    createRequire,
    isBuiltin,
    builtinModules: [...builtins.keys()],
    _cache: cache,
    _resolveFilename: resolve,
  });
  Object.defineProperty(globalThis, "__wusrtModules", { value: Object.freeze({ load }) });
  delete globalThis.__wusrtSpawn;
  const manifest = Object.create(null);
  for (const [id, api] of builtins) {
    manifest[id] =
      id === "process"
        ? [
            "argv",
            "env",
            "cwd",
            "platform",
            "arch",
            "pid",
            "versions",
            "stdin",
            "stdout",
            "stderr",
            "hrtime",
            "nextTick",
            "memoryUsage",
          ]
        : (id === "console" ? Object.getOwnPropertyNames(api) : Object.keys(api)).filter(
            (name) => !name.startsWith("_") && name !== "default",
          );
  }
  return JSON.stringify(manifest);
})(__wusrtModule, __wusrtSpawn);
