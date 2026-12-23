(() => {
  const types = {
    isArrayBufferView: ArrayBuffer.isView,
    isTypedArray: (v) => ArrayBuffer.isView(v) && !(v instanceof DataView),
    isAnyArrayBuffer: (v) =>
      v instanceof ArrayBuffer ||
      (typeof SharedArrayBuffer !== "undefined" && v instanceof SharedArrayBuffer),
    isNativeError: (v) => v instanceof Error,
  };
  for (const name of [
    "ArrayBuffer",
    "SharedArrayBuffer",
    "DataView",
    "Date",
    "RegExp",
    "Promise",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Int8Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "Int16Array",
    "Uint16Array",
    "Int32Array",
    "Uint32Array",
    "Float32Array",
    "Float64Array",
    "BigInt64Array",
    "BigUint64Array",
  ]) {
    const C = globalThis[name];
    types["is" + name] = (value) => !!C && value instanceof C;
  }
  function check(fn) {
    if (typeof fn !== "function") throw TypeError("expected a function");
    return fn;
  }
  function promisify(fn) {
    check(fn);
    const custom = fn[promisify.custom];
    const wrapped =
      custom === undefined
        ? function (...args) {
            return new Promise((resolve, reject) => {
              args.push((err, v) => (err ? reject(err) : resolve(v)));
              Reflect.apply(fn, this, args);
            });
          }
        : check(custom);
    Object.defineProperty(wrapped, promisify.custom, { value: wrapped, configurable: true });
    return wrapped;
  }
  promisify.custom = Symbol.for("nodejs.util.promisify.custom");
  function callbackify(fn) {
    check(fn);
    return function (...args) {
      const done = check(args.pop()).bind(this);
      Reflect.apply(fn, this, args).then(
        (value) => queueMicrotask(() => done(null, value)),
        (err) =>
          queueMicrotask(() =>
            done(
              err ||
                Object.assign(Error("Promise was rejected with a falsy value"), {
                  code: "ERR_FALSY_VALUE_REJECTION",
                  reason: err,
                }),
            ),
          ),
      );
    };
  }
  function inherits(ctor, base) {
    Object.defineProperty(check(ctor), "super_", {
      value: check(base),
      writable: true,
      configurable: true,
    });
    Object.setPrototypeOf(ctor.prototype, base.prototype);
  }
  function quote(text) {
    const q = text.includes("'") && !text.includes('"') ? '"' : "'";
    return (
      q +
      JSON.stringify(text)
        .slice(1, -1)
        .replace(/\\"/g, '"')
        .replaceAll(q, "\\" + q) +
      q
    );
  }
  function inspect(value, options = {}) {
    const seen = new Map();
    let count = 0;
    function visit(v, depth) {
      if (typeof v === "string") return quote(v);
      if (typeof v === "bigint") return String(v) + "n";
      if (typeof v === "function")
        return v.name ? "[Function: " + v.name + "]" : "[Function (anonymous)]";
      if (Object.is(v, -0)) return "-0";
      if (!v || typeof v !== "object") return String(v);
      if (seen.has(v)) {
        if (!seen.get(v)) seen.set(v, ++count);
        return "[Circular *" + seen.get(v) + "]";
      }
      if (options.customInspect !== false && typeof v[inspect.custom] === "function") {
        const custom = v[inspect.custom](depth, options, inspect);
        if (typeof custom === "string") return custom;
        if (custom !== v) return visit(custom, depth);
      }
      if (v instanceof RegExp || v instanceof Error) return String(v);
      if (v instanceof Date) return Number.isNaN(+v) ? "Invalid Date" : v.toISOString();
      const array = Array.isArray(v);
      if (depth < 0) return array ? "[Array]" : "[Object]";
      seen.set(v, 0);
      const fields = [];
      const keys = Object.keys(v);
      if (options.sorted && !array) keys.sort();
      for (const key of keys) {
        const prop = Object.getOwnPropertyDescriptor(v, key);
        const item = prop.get ? "[Getter]" : prop.set ? "[Setter]" : visit(prop.value, depth - 1);
        const label = /^[a-z_$][\w$]*$/i.test(key) ? key : quote(key);
        fields.push(array ? item : label + ": " + item);
      }
      const ref = seen.get(v);
      seen.delete(v);
      const body = fields.length ? " " + fields.join(", ") + " " : "";
      return (ref ? "<ref *" + ref + "> " : "") + (array ? "[" + body + "]" : "{" + body + "}");
    }
    return visit(value, options.depth === null ? Infinity : (options.depth ?? 2));
  }
  inspect.custom = Symbol.for("nodejs.util.inspect.custom");
  function formatWithOptions(options, ...args) {
    const display = (v) => (typeof v === "string" ? v : inspect(v, options));
    if (typeof args[0] !== "string" || args.length === 1) return args.map(display).join(" ");
    let i = 1;
    const text = args[0].replace(/%[sdifjoOc%]/g, (token) => {
      if (token === "%%") return "%";
      if (i === args.length) return token;
      const v = args[i++];
      switch (token) {
        case "%s":
          return typeof v === "object" && v !== null
            ? inspect(v, { ...options, depth: 0 })
            : typeof v === "bigint"
              ? String(v) + "n"
              : String(v);
        case "%i":
        case "%d":
          if (typeof v === "bigint") return String(v) + "n";
          if (typeof v === "symbol") return "NaN";
          return String(token === "%i" ? parseInt(v) : Number(v));
        case "%f":
          return typeof v === "symbol" ? "NaN" : String(parseFloat(v));
        case "%j":
          try {
            return JSON.stringify(v);
          } catch (e) {
            if (/circul|cycl/i.test(e.message)) return "[Circular]";
            throw e;
          }
        case "%c":
          return "";
        default:
          return inspect(v, options);
      }
    });
    return [text, ...args.slice(i).map(display)].join(" ");
  }
  const format = (...args) => formatWithOptions({}, ...args);
  const stripVTControlCharacters = (text) =>
    text.replace(/(?:\x1b\[|\x9b)[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, "");
  __builtins.set("util/types", types);
  __builtins.set("util", {
    types,
    TextEncoder,
    TextDecoder,
    promisify,
    callbackify,
    inherits,
    inspect,
    format,
    formatWithOptions,
    stripVTControlCharacters,
  });
})();
