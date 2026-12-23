// A common calling convention for WusRT, node:ffi and bun:ffi clients.
((host) => {
  const names =
    "void bool char int8_t uint8_t int16_t uint16_t int32_t uint32_t int64_t uint64_t i8 u8 i16 u16 i32 u32 i64 u64 isize usize int uint float double f32 f64 pointer ptr buffer cstring".split(
      " ",
    );
  const FFIType = Object.freeze(Object.fromEntries(names.map((name) => [name, name])));
  function dlopen(path, definitions) {
    if (typeof path !== "string" || !path || !definitions || typeof definitions !== "object")
      throw new TypeError("expected a library path and symbol definitions");
    const list = Object.entries(definitions).map(([name, def]) => {
      const args = def.arguments ?? def.args ?? [];
      const ret = def.return ?? def.returns ?? "void";
      if (
        !Array.isArray(args) ||
        !args.every((t) => typeof t === "string") ||
        typeof ret !== "string"
      )
        throw new TypeError("invalid FFI signature for " + name);
      return [name, args, ret];
    });
    const id = host("open", path, JSON.stringify(list));
    const functions = Object.create(null);
    for (const [name] of list) {
      functions[name] = (...args) => host("call", id, name, ...args);
    }
    const close = () => host("close", id);
    return { lib: { close }, functions, symbols: functions, close };
  }
  WusRT.ffi = Object.freeze({ dlopen, FFIType, suffix: __wusrtSuffix, enabled: __wusrtFFIEnabled });
})(__wusrtFFI);
