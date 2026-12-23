// Common synchronous calling convention for WusRT, node:ffi and bun:ffi.
((host) => {
  const names =
    "void bool char int8_t uint8_t int16_t uint16_t int32_t uint32_t int64_t uint64_t i8 u8 i16 u16 i32 u32 i64 u64 isize usize int uint float double f32 f64 pointer ptr buffer cstring".split(
      " ",
    );
  const FFIType = Object.freeze(Object.fromEntries(names.map((name) => [name, name])));
  const typeNames =
    "VOID POINTER BUFFER ARRAY_BUFFER BOOL CHAR STRING FLOAT DOUBLE INT_8 UINT_8 INT_16 UINT_16 INT_32 UINT_32 INT_64 UINT_64 FLOAT_32 FLOAT_64".split(
      " ",
    );
  const types = Object.freeze(
    Object.fromEntries(typeNames.map((key) => [key, key.replace("_", "").toLowerCase()])),
  );

  class DynamicLibrary {
    #id;
    #symbols = Object.create(null);
    #functions = Object.create(null);
    #bindings = new Map();

    constructor(path) {
      if (typeof path !== "string" || !path) throw new TypeError("expected a library path");
      this.#id = host("open", path);
    }
    close() {
      host("close", this.#id);
      this.#id = 0;
      this.#bindings.clear();
    }
    #checkOpen() {
      if (!this.#id) throw new Error("FFI library is closed");
    }
    registerCallback(def, fn) {
      this.#checkOpen();
      if (typeof fn !== "function" || !def || def.threadsafe || def.fixedArgs !== undefined)
        throw TypeError("expected a synchronous fixed-signature callback");
      return host(
        "register",
        this.#id,
        JSON.stringify([def.arguments ?? def.args ?? [], def.return ?? def.returns ?? "void"]),
        fn,
      );
    }
    unregisterCallback(ptr) {
      this.#checkOpen();
      return host("unregister", this.#id, ptr);
    }
    getSymbol(name) {
      this.#checkOpen();
      if (typeof name !== "string") throw new TypeError("expected a symbol name");
      return (this.#symbols[name] ??= host("address", this.#id, name));
    }
    getSymbols() {
      this.#checkOpen();
      return Object.assign(Object.create(null), this.#symbols);
    }
    get functions() {
      this.#checkOpen();
      return Object.assign(Object.create(null), this.#functions);
    }
    getFunctions(definitions) {
      this.#checkOpen();
      if (definitions === undefined) return this.functions;
      if (!definitions || typeof definitions !== "object" || Array.isArray(definitions))
        throw new TypeError("expected symbol definitions");
      const result = Object.create(null);
      for (const [name, def] of Object.entries(definitions))
        result[name] = this.getFunction(name, def);
      return result;
    }
    getFunction(name, def) {
      this.#checkOpen();
      if (!def || typeof def !== "object") throw new TypeError("expected an FFI signature");
      const params = def.arguments ?? def.args ?? [];
      const ret = def.return ?? def.returns ?? "void";
      const fixed = def.fixedArgs ?? null;
      if (
        !Array.isArray(params) ||
        !params.every((t) => typeof t === "string") ||
        typeof ret !== "string" ||
        (fixed !== null && (!Number.isInteger(fixed) || fixed < 1 || fixed > params.length))
      )
        throw new TypeError("invalid FFI signature for " + name);
      const pointer = this.getSymbol(name);
      const signature = JSON.stringify([name, params, ret, fixed]);
      let fn = this.#bindings.get(signature);
      if (!fn) {
        const id = this.#id;
        const slot = host("bind", id, signature);
        fn = (...args) => host("call", id, slot, ...args);
        Object.defineProperties(fn, {
          name: { value: name },
          pointer: { value: pointer, enumerable: true },
        });
        this.#bindings.set(signature, fn);
      }
      return (this.#functions[name] = fn);
    }
    toFunction(pointer, def) {
      this.#checkOpen();
      // Never accept an arbitrary address or a symbol from a different handle.
      const name = Object.keys(this.#symbols).find((key) => this.#symbols[key] === pointer);
      if (name === undefined) throw new TypeError("unknown FFI symbol address");
      return this.getFunction(name, def);
    }
  }

  function dlopen(path, definitions) {
    const lib = new DynamicLibrary(path);
    try {
      const functions = lib.getFunctions(definitions);
      return { lib, functions, symbols: functions, close: () => lib.close() };
    } catch (error) {
      lib.close();
      throw error;
    }
  }
  const dlclose = (lib) => lib.close();
  const dlsym = (lib, name) => lib.getSymbol(name);
  WusRT.ffi = Object.freeze({
    getRawPointer: (value) => host("pointer", value),
    toArrayBuffer(ptr, length, copy = true) {
      if (typeof copy !== "boolean") throw new TypeError("copy must be a boolean");
      return host(copy ? "copy" : "view", ptr, length);
    },
    dlopen,
    dlclose,
    dlsym,
    DynamicLibrary,
    types,
    FFIType,
    suffix: __wusrtSuffix,
    enabled: __wusrtFFIEnabled,
  });
})(__wusrtFFI);
