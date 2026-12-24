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

## Node.js built-ins

The built-in registry serves ES modules and CommonJS. For example, the
default export of `node:os` is also returned by `require("os")`. Check
availability with `isBuiltin` from `node:module`. Modules implement subsets
of Node.js. The primary test environment is Linux x86-64.

```js
import { availableParallelism, cpus, totalmem } from "node:os";
import { open } from "node:fs/promises";
import { createHash } from "node:crypto";

console.log(availableParallelism(), cpus().length, totalmem());
const file = await open(new URL(import.meta.url), "r");
try {
  const bytes = await file.readFile();
  console.log(bytes.length, createHash("sha256").update(bytes).digest("hex"));
} finally {
  await file.close();
}
```

| Module | Available operations and limits |
| --- | --- |
| `os` | Host identity, architecture, byte order, memory, uptime, load, CPU model and times, available parallelism, network interfaces, user information, home and temporary directories, process priority and selected constants. Linux uses system calls and procfs. Results depend on permissions and namespace visibility. |
| `path`, `path/posix`, `path/win32` | Parse, format, normalize, join, resolve, relative paths, basename, dirname, extension, root and namespace handling. Windows paths work lexically on Linux. Glob matching is unavailable. |
| `events` | EventEmitter, prepended and one-shot listeners, symbols, error monitoring, rejection capture, promise-based once and cancellable async iteration. Listener limits are stored without warning emission. |
| `buffer` | Global Buffer, allocation, encoding, concatenation, search, slicing, copying, fixed-width integer and floating point access. Unsafe allocation methods return zeroed storage. Slices share bytes and typed array inputs to Buffer.from copy elements. |
| `fs`, `fs/promises` | File and directory operations listed below. Async work uses the Tokio blocking pool. |
| `crypto` | SHA-256/384/512, incremental hashing, HMAC, timingSafeEqual, random bytes, random integers, UUIDs and random filling. The Web Crypto subset exposes getRandomValues and randomUUID. |
| `util`, `util/types`, `console` | Callback and promise adapters, inheritance, common type tests, text codecs, basic inspection and formatting, ANSI stripping and Console instances with separate writable output and error targets. Inspection and color options are partial. |

### Terminal applications on Linux

`node:stream` exposes Stream, Readable, Writable and finished.
The readable subset supports piping into writable streams, pause/resume,
async iteration and Readable.from. Writable streams support custom write
and final hooks, backpressure, drain events and corking. Use
`node:stream/promises` for promise-based finished and `node:string_decoder`
to join split character sequences. Duplex, Transform and pipeline remain
unsupported. TextEncoder.encodeInto counts UTF-16 input units and UTF-8
output bytes, stopping before an incomplete character.

`node:tty` handles the three standard descriptors. WusRT polls for input
while stdin is active, reports window changes during terminal input and
restores the previous termios settings on normal exit or JS failure.
Pause stdin when done. The process object is an EventEmitter with binary
stdio, nextTick (queued as a microtask), hrtime and RSS measurements.
`node:perf_hooks` exposes the monotonic performance clock. A pending
AbortSignal.timeout does not keep the process running by itself.

### Files and buffers

Use `readFile`, `writeFile`, `appendFile`, `stat`, `lstat`, `readdir`,
`access`, `realpath`, `readlink`, `mkdir`, `rename`, `copyFile`, `unlink`,
`rmdir` and `rm` through callbacks, the corresponding Sync methods, or
`fs.promises`. Paths can be strings, UTF-8 buffers or file URL objects.
A read without an encoding returns a Buffer. Directory listings support
`withFileTypes`. Use `COPYFILE_EXCL` to reject an existing destination.
An already aborted signal rejects a file read or write before dispatch.
Cancellation of running disk operations is unavailable.

`fs.promises.open` returns a handle supporting read, write, readFile,
writeFile, appendFile, stat, truncate, sync, datasync and close. Use an
append mode for appending. Close waits for operations in progress.
Positioned I/O uses Unix file operations. Check the byte count from
individual reads and writes. Reads may return at most 1 MiB per call.
Whole-file APIs buffer their input. File streams, watchers, numeric descriptor
APIs, recursive directory listings and BigInt stats remain unsupported.

## Native libraries

`wrt run app.mjs` enables synchronous C ABI calls by default. Run only
trusted code and dependencies. Use `wrt run --deny-ffi app.mjs` to disable
the native bridge for this invocation. This does not sandbox the process
or restrict child processes. The older `--allow-ffi` flag is still accepted. Building the bundled libffi on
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
- Use FFI only with trusted code. Incorrect signatures, invalid pointers
  and out-of-bounds accesses can corrupt memory or crash the process.
  The caller owns buffer lengths and native resource lifetimes. Never retain
  JS memory across calls or use native pointers after unloading their library.

`lib.registerCallback(signature, fn)` returns a BigInt function pointer.
Only synchronous callbacks on the calling thread during an active FFI call
are supported. Use scalar or pointer arguments, and a scalar, pointer or
void result. A thrown exception is propagated when the native call returns.
Unregister with `lib.unregisterCallback(pointer)` after the native library
stops using it. Releasing callbacks or libraries inside a callback is
rejected. Background-thread callbacks and by-value structs are unsupported.

`getRawPointer(buffer)` returns the address of a live ArrayBuffer or view.
Keep the owner alive. Do not transfer, resize or detach the backing store
while a pointer is in use, including inside callbacks.
`toArrayBuffer(pointer, byteLength)` copies initialized readable bytes into
JS memory by default. Pass `false` as the third argument to wrap the address
as a writable fixed-length ArrayBuffer without copying. Changes are visible
in both directions. Views into live JS allocations exposed by `getRawPointer`
keep their owner alive and prevent transfer or resize until collection.
For foreign memory the caller must keep the allocation initialized, writable,
and valid until every view is gone. Do not free it, unload the owning library,
or allow concurrent native access. WusRT never frees borrowed native memory.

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
  Boa's simple executor and schedules a poll every 4 ms while children are active.
  When only timers remain, WusRT sleeps until the next timer in intervals
  of at most 8 ms.
- `process` and `node:process` expose argv, env, cwd, pid, platform and arch. The small `Bun`
  compatibility object exposes argv, env, which, stringWidth and a subprocess
  API for captured UTF-8 stdout.
- All three native tiers are enabled by default on Linux x86-64. To compare
  against the interpreter, build the isolated package with
  `--no-default-features`. Cargo may unify engine features across a wider
  workspace build.

### Child processes

`node:child_process.spawn(file[, args][, options])` defaults to separate
binary stdin, stdout and stderr pipes. Set `cwd`, `env`, `signal`, `timeout`
or `killSignal` as needed. Standard descriptors accept `pipe`, `ignore`,
`inherit`, and on Unix the parent descriptor numbers 0, 1 and 2.
Use `close` to wait for output to drain. `exit` reports the process status
and may arrive earlier.

On Unix, each extra `pipe` is an independent duplex socket. Writes accept
strings and byte views, and `end()` closes the sending half. Incoming chunks
are Buffers unless you call `setEncoding()`. They can split or combine messages.

```js
import { spawn } from "node:child_process";
const child = spawn("sh", ["-c", "cat <&4 >&5"], {
  stdio: ["ignore", "ignore", "inherit", null, "pipe", "pipe"],
});
child.stdio[5].on("data", bytes => console.log(bytes.toString("hex")));
child.stdio[4].end(new Uint8Array([0, 255]));
```

One extra `ipc` entry enables Node's JSON protocol for a compatible child.
Use `child.send(value)`, the `message` event, `child.connected`, and
`child.disconnect()`. On Linux, macOS and Android, a WusRT child can also
receive a channel from a WusRT or Node.js parent. Use `process.on("message", fn)`,
`process.send(value)` and `process.disconnect()` in the child.
Passing handles and advanced serialization are
unsupported. Shell wrapping, detached execution, and changing credentials
are unsupported. Named and numeric signals are implemented on Linux.

### JIT statistics

Inspect native loop activity from JavaScript with `WusRT.jitStats(fn)`.
The per-loop `iterations` and `compileNs` arrays use SnakeDance, Graviton,
Inferno order. Each entry also reports `bailouts` and `regionDecodes`.
The function returns null when built without JIT support.

## Tests

```sh
cargo test --locked -p wusrt
cargo build --locked --release -p wusrt
python3 wusrt/tests/node_compat.py target/release/wrt
```

The comparison runs the same fixtures on the installed Node.js and WusRT.
Use Linux with glibc, a loopback interface and Node.js 26 for the full set.
The FFI comparison is skipped if Node.js lacks `node:ffi`. Volatile values such as free memory and
random data are checked against expected ranges and formats.

### OpenTerMu integration test

Use a local checkout with dependencies installed, including the OpenTUI
native library for your host. Install mpv for the playback check.
OpenTUI loads a native library, so only run this with trusted dependencies.

```sh
python3 wusrt/tests/opentermu.py target/release/wrt /path/to/opentermu
cd /path/to/opentermu
/path/to/wustite/target/release/wrt run src/index.ts
```

The test checks FFI denial, terminal cleanup on errors, rendering in a
PTY, resizing, navigation, Korean input, search, queue changes and exit.
Search uses the installed youtubei.js with a local response. Artwork uses
a two-pixel PNG decoded by the installed native library. Playback uses a
local silent WAV through mpv with null audio output and descriptor 3 IPC.
These checks do not contact YouTube or verify audible playback.
