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

`wrt run --allow-ffi app.mjs` enables synchronous fixed-signature C ABI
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
  Callbacks, variadic calls, by-value structs and reentry into JS are unsupported.

## OpenTerMu

The first target is OpenTerMu at commit `b5669c8` on Linux x86-64.
Install the project's locked dependencies in its checkout first. The
player uses mpv and yt-dlp. OpenTerMu also explicitly selects Bun as a
JavaScript helper for yt-dlp. WusRT itself parses TypeScript with Oxc
and executes the result in Wustite.

```sh
(cd ~/opentermu && bun install --frozen-lockfile)
./target/release/wrt run ~/opentermu/src/index.ts
./target/release/wrt run --allow-ffi ~/opentermu/src/index.ts
```

Use `/` to edit a search, `2` for the queue, `3` for lyrics, `?` for
help and `q` to leave. The app needs an interactive terminal.

When resolution finds `@opentui/core` 0.9.17, WusRT announces and loads
its own `wusrt:opentui` text adapter. Only the subset used by this app
is implemented. It handles terminal size, keys, text input, colors and
sampled RGBA artwork. With `--allow-ffi` on Linux x86-64, it imports the companion package
and uses libopentui.so context ABI 2 to decode compressed thumbnails.
The adapter copies pixels into JavaScript memory and releases each native
image and context. Without FFI the application uses generated sleeves.
The full OpenTUI JS renderer still needs additional Node modules such as
events and stream. Other versions follow ordinary package resolution.

## Current scope

- Oxc removes TypeScript syntax without type checking. The loader caches ES
  modules, resolves relative paths, directory entries and package exports,
  and supports dynamic imports and top-level await. JSX and package
  installation are unsupported.
- Boa supplies console, timers, URL, encoding and Fetch API objects. HTTP
  work runs on Tokio workers. Responses are buffered. The event loop uses
  Boa's simple executor and polls terminal and child events every 16 ms.
- `process` and `node:process` expose argv, env and cwd. The small `Bun`
  compatibility object exposes argv, env, which, stringWidth and a subprocess
  API for captured UTF-8 stdout. `node:child_process.spawn` supports only
  the Unix descriptor-3 duplex line protocol needed by the player.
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
cargo build --locked --release -p wusrt
python3 wusrt/tests/opentermu.py target/release/wrt ~/opentermu
```

The Python test uses a pseudo-terminal. It opens the original entry point,
navigates tabs, enters Korean text and verifies terminal restoration. A
second run repeats navigation with FFI enabled. The search run feeds a
synthetic search response through the installed
youtubei.js library and checks queue edits. The artwork
test loads emoji-regex via CommonJS and ES import, then checks the exact
RGBA pixels produced by the original Artwork class from an offline PNG.
A final run uses the original
MPVPlayer with a temporary silent WAV and mpv's null audio output. No
external music service is contacted by these tests.
