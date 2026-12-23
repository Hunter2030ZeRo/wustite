# WusRT

`wrt` runs JavaScript, CommonJS and TypeScript ES modules on Wustite. The Cargo package
is `wusrt`. Build from the Wustite workspace root.

```sh
cargo build --locked --release -p wusrt
./target/release/wrt run /path/to/main.ts arg1 arg2
```

Only run trusted code. Scripts inherit access to your environment, network
and local processes. The runtime has no sandbox.

## CommonJS and ES modules

Run a CommonJS entry with `wrt run main.cjs`. Each module gets its own
`exports`, `require`, `module`, `__filename` and `__dirname`. Resolution
uses Oxc with separate `node` + `require` and `node` + `import` conditions.
It handles package exports, directory entries, JSON, relative files and
ancestor node_modules directories. Explicit .cjs and .mjs extensions take
precedence. For .js files, the package type or detected syntax selects
the loader.

```js
import { createRequire, isBuiltin } from "node:module";
const require = createRequire(import.meta.url);
console.log(isBuiltin("node:process"), require.resolve("./config.json"));
const config = require("./config.json");
```

`createRequire` accepts absolute paths, local file URLs and URL objects.
The loader also provides `Module`, `builtinModules`, `require.cache`,
`require.main`, `require.resolve.paths`, and the file URL conversion
helpers in `node:url`. CommonJS publishes partial exports for cycles and
removes failed entries for retry. ES imports of CommonJS use that same
cache. The default export is the final module.exports. Named exports
are snapshots of simple top-level assignments and object literal keys.
Use dynamic import for ES modules from CommonJS. Synchronous require of
ES modules, loader hooks and Node native addons are unsupported.

## Native libraries

`wrt run --allow-ffi app.mjs` enables synchronous C ABI
calls. The default rejects native calls. Building the bundled libffi on
Linux requires a C toolchain and make. The three entry points
`wusrt:ffi`, `node:ffi` and `bun:ffi` expose the same subset through
both import and require. The following example targets Linux with glibc.

```js
import { dlopen } from "wusrt:ffi";
const lib = dlopen("libc.so.6", {
  strlen: { args: ["cstring"], returns: "usize" },
});
try {
  console.log(lib.symbols.strlen("한글")); // 6n
} finally {
  lib.close();
}
```

- The alternate spelling uses `arguments` and `return` with
  `{ lib, functions }` as the result. Closing twice is harmless.
- Use i8/u8 through i64/u64, isize/usize, f32/f64, bool, ptr, buffer,
  cstring or a void result. Integer arguments must fit the declared width.
  Pass BigInt beyond the safe Number range. 64-bit and pointer-sized
  integers and raw pointer results use BigInt on x86-64.
- A buffer argument borrows an ArrayBuffer, typed array or DataView for
  one call. Views preserve offsets and overlapping writes. A ptr accepts
  those same buffers, a native address or null. Strings are copied as
  NUL-terminated UTF-8. Returned cstrings must remain readable until copied.
- Only enable FFI for trusted code. Incorrect signatures, invalid pointers
  and out-of-bounds accesses can corrupt memory or crash the process.
  The caller owns buffer lengths and native resource lifetimes. Never retain
  JS memory across calls or use native pointers after unloading their library.
  Callbacks, by-value structs and reentry into JS are unsupported.

To resolve functions later, construct a `DynamicLibrary` or use the `lib`
returned by `dlopen`. Use `lib.getSymbol(name)` or `dlsym(lib, name)` for
a BigInt address. `lib.toFunction(address, signature)` only accepts addresses
resolved on that handle. `lib.getFunctions(definitions)` binds a group.
`dlclose(lib)` invalidates all bindings, including previously copied functions.

For variadic C functions, WusRT's `fixedArgs` counts the parameters before
the ellipsis. Declare every argument, including the tail. Each distinct
signature gets a reusable binding. The tail promotes narrow integers and
booleans to int and float to double after checking the declared input type.

```js
import { DynamicLibrary, types } from "node:ffi";
const libc = new DynamicLibrary("libc.so.6");
try {
  const print = libc.getFunction("snprintf", {
    arguments: [types.BUFFER, "usize", types.STRING, "i16", "f32"],
    fixedArgs: 3,
    return: "int",
  });
  const bytes = new Uint8Array(64);
  const length = print(bytes, bytes.length, "%d %.1f", 42, 1.5);
  console.log(new TextDecoder().decode(bytes.subarray(0, length))); // 42 1.5
} finally {
  libc.close();
}
```

## Package compatibility

Installed packages use their own entry points and exports in both FFI modes.
The loader reports an unsupported built-in ES import with its specifier
and the path of the importing module. Enabling FFI permits native calls
through the supported interfaces. It does not change package resolution.

## Current scope

- Oxc removes TypeScript syntax without type checking. The loader caches ES
  modules, resolves relative paths, directory entries and package exports,
  and supports dynamic imports and top-level await. JSX and package
  installation are unsupported.
- Boa supplies console, timers, URL, encoding and Fetch API objects. HTTP
  work runs on Tokio workers. Responses are buffered. The event loop uses
  Boa's simple executor and polls active child processes every 16 ms.
- `process` and `node:process` expose argv, env and cwd. The small `Bun`
  compatibility object exposes argv, env, which, stringWidth and a subprocess
  API for captured UTF-8 stdout. `node:child_process.spawn` supports only
  line-oriented duplex IPC on Unix file descriptor 3.
- All three native tiers are enabled by default on Linux x86-64. To compare
  against the interpreter, build the isolated package with
  `--no-default-features`. Cargo may unify engine features across a wider
  workspace build.

Inspect native loop activity from JavaScript with `WusRT.jitStats(fn)`.
The per-loop `iterations` and `compileNs` arrays use SnakeDance, Graviton,
Inferno order. Each entry also reports `bailouts` and `regionDecodes`.
The function returns null when built without JIT support.

## Tests

```sh
cargo test --locked -p wusrt
```

The separate `tests/opentermu.py` integration test exercises an external
application. Its UI and artwork checks remain unsupported while the
installed OpenTUI package requires additional Node.js APIs.
