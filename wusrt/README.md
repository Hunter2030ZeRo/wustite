# WusRT

`wrt` runs JavaScript and TypeScript ES modules on Wustite. The Cargo package
is `wusrt`. Build from the Wustite workspace root.

```sh
cargo build --locked --release -p wusrt
./target/release/wrt run /path/to/main.ts arg1 arg2
```

Only run trusted code. Scripts inherit access to your environment, network
and local processes. The runtime has no sandbox.

## OpenTerMu

The first target is OpenTerMu at commit `b5669c8` on Linux x86-64.
Install the project's locked dependencies in its checkout first. The
player uses mpv and yt-dlp. OpenTerMu also explicitly selects Bun as a
JavaScript helper for yt-dlp. WusRT itself parses TypeScript with Oxc
and executes the result in Wustite.

```sh
(cd ~/opentermu && bun install --frozen-lockfile)
./target/release/wrt run ~/opentermu/src/index.ts
```

Use `/` to edit a search, `2` for the queue, `3` for lyrics, `?` for
help and `q` to leave. The app needs an interactive terminal.

When resolution finds `@opentui/core` 0.9.17, WusRT announces and loads
its own `wusrt:opentui` text adapter. Only the subset used by this app
is implemented. It handles terminal size, keys, text input, colors and
sampled RGBA artwork. Compressed thumbnails fall back to the generated
record sleeves. The native OpenTUI library and Node/Bun FFI are unsupported.
Other versions follow ordinary package resolution.

## Current scope

- Oxc removes TypeScript syntax without type checking. The loader caches ES
  modules, resolves relative paths, directory entries and package exports,
  and supports dynamic imports and top-level await. It does not implement
  CommonJS, JSX or package installation.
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
second run feeds a synthetic search response through the installed
youtubei.js library and checks queue edits. A final run uses the original
MPVPlayer with a temporary silent WAV and mpv's null audio output. No
external music service is contacted by these tests.
