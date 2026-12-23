<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/wustite-dark.svg">
    <img alt="Wustite" width="410" src="assets/wustite-light.svg">
  </picture>
</h1>

<p align="center">
  <a href="https://github.com/boa-dev/boa"><img alt="Built on Boa" src="https://img.shields.io/badge/built_on-Boa-f7df1e?logo=javascript"></a>
  <a href="Cargo.toml"><img alt="Rust 1.100+" src="https://img.shields.io/badge/Rust-1.100%2B-ed571e?logo=rust"></a>
  <a href="docs/snakedance.md"><img alt="Native JIT on Linux x86-64" src="https://img.shields.io/badge/JIT-Linux%20x86--64-3977c4?logo=linux"></a>
  <a href="LICENSE-MIT"><img alt="MIT or Unlicense" src="https://img.shields.io/badge/license-MIT%20or%20Unlicense-37875b"></a>
</p>

**Wustite** is an experimental JavaScript engine written in Rust 🦀 and forked from [Boa](https://github.com/boa-dev/boa).
It starts in Boa's bytecode interpreter. When the projected savings on a loop cover the cost of compilation,
**SnakeDance** emits x86-64 machine code directly. A long-running loop can move on to
**Graviton** and **Inferno** before the function returns.

## ⚡️ Quick start

With [Rust](https://rustup.rs/) 1.100 or newer, try the interpreter and then run your first native loop.

```sh
git clone https://github.com/Hunter2030ZeRo/wustite.git
cd wustite
cargo run --locked -p boa_cli -- examples/scripts/helloworld.js
cargo run --locked -p boa_engine --features snakedance --example snakedance
```

The SnakeDance example calls `sum(20_000)` 600 times and checks every answer. It times the first call
and reports the median and p95 of the last 100 calls. Native builds also print per-tier statistics.

> [!NOTE]
> Native compilation is opt-in on **Linux x86-64**. Other targets use the interpreter.
> All three native tiers use the built-in x86-64 emitter. No external compiler library is required.

## 🐍 Inside SnakeDance

How soon is a loop worth compiling? Consider the function in the [example](core/engine/examples/snakedance.rs).

```js
function sum(n) {
  let x = 0;
  for (let i = 0; i < n; i++) x += i;
  return x;
}

sum(20_000); // 199990000
```

**Before the first call**, the bytecode compiler records where the loop starts, jumps back and exits.
Wustite builds the rest of the [structure map](docs/structure_map.md) on demand in native builds.

**On the fifth jump back**, the interpreter can already estimate the remaining work for a loop like this one.
If the expected savings cover compilation, SnakeDance can start while the first call is still running.

**As the loop heats up**, the next compiler takes the validated plan, including the branch targets
and the set of registers to write back. Each backend generates its own code without decoding the loop again.

| Tier | Engine                                                             | What happens here                                                | Cargo feature on `boa_engine` |
| ---- | ------------------------------------------------------------------ | ---------------------------------------------------------------- | ----------------------------- |
| 0    | [Boa VM](docs/vm.md)                                               | Executes bytecode and collects loop profiles when JIT is enabled | Default                       |
| 1    | [SnakeDance](docs/snakedance.md)                                   | Emits native code for a trace or a whole loop region             | `snakedance`                  |
| 2    | [Graviton](core/engine/src/vm/jit/compiler/snakedance/graviton.rs) | Optimizes a stable plan using low-cost local passes              | `jit-graviton`                |
| 3    | [Inferno](core/engine/src/vm/jit/compiler/snakedance/inferno.rs)   | Specializes hot loops from either lower tier                     | `jit` or `jit-inferno`        |

Selecting a native tier also enables all lower tiers. Promotion happens at the next eligible entry.
Graviton balances compilation cost and generated code quality with local optimizations.
Inferno spends more time on [loop and array optimizations](docs/snakedance.md#optimizing-tiers).
[Adaptive promotion](docs/snakedance.md#adaptive-promotion) uses the structure map and recent batches.
A stable counted loop or indexed read can go directly from SnakeDance to Inferno.
The original fixed policy remains selectable per code block.

The optional [Inferno AOT example](docs/inferno-aot.md) compiles a scalar loop before its first call
and loads the trusted native image in another process on Linux x86-64.

### 🔬 Watch the handoff

Inspect `sum` without calling it, then run it with all three native compilers enabled.

```sh
cargo run --locked -p boa_engine --features structure-map --example structure_map
cargo run --locked -p boa_engine --features jit --example snakedance
```

The first example finds **20 instructions, 6 basic blocks and 2 regions** in this version of `sum`.
The second prints `LoopStats`. Here are three fields from a run on Linux x86-64.

```text
region_decodes: 1
tier_reuses: [1, 1]
iterations: [219985, 279986, 11499425]
```

That's one decode of the loop and two successful handoffs. The three entries in `iterations`
count loop iterations completed by SnakeDance, Graviton and Inferno, in that order. The exact split can vary.

### 🧩 Beyond integer loops

- **Branches.** SnakeDance can trace the path taken through an integer loop. Frequent guard misses can trigger compilation of [both arms and their join](docs/snakedance.md#trace-and-region-selection).
- **Registers.** Integer plans start with linear scan. Wustite tries [graph coloring](docs/snakedance.md#adaptive-register-allocation) when fewer memory accesses could repay recompilation before Graviton takes over.
- **JavaScript values.** [Number regions](docs/snakedance.md#javascript-number-regions) handle patterns such as `a[i] * b[i]` on typed arrays, `rows[i].price`, string length and small single-argument calls. A getter, a proxy or a failed type check can send execution back to the interpreter.

## 📊 Benchmarks

Compare the interpreter and SnakeDance on the same [JavaScript workloads](core/engine/examples/js_workloads.rs).
The harness checks results against the interpreter and reports cold calls separately from warm samples.

```sh
cargo run --locked --release -p boa_engine --example js_workloads
cargo run --locked --release -p boa_engine --features snakedance --example js_workloads
```

**When does a structure map help?** In a [13-case experiment](docs/structure_map.md#initial-measurements)
on a Core Ultra 9 185H, we measured the time from parsing to the first return. Building region data on demand
and adapting when to compile cut median startup time by **3.31%** compared with building the full map eagerly.
Across the 12 cases that ran native code, the first JIT preparation and compilation took **21.19% longer**.
Warm time changed by less than 0.1%.

See the [four map strategies](docs/structure_map.md#controlled-snakedance-ablation) or
[compare all three Number backends](docs/snakedance.md#comparing-number-backends) on your own machine.

## 🚀 Embed Wustite in Rust

The fork keeps Boa's crate names. To use SnakeDance in your own project, point Cargo at this repository.

```toml
[dependencies]
boa_engine = { git = "https://github.com/Hunter2030ZeRo/wustite.git", features = ["snakedance"] }
```

Try the following in `src/main.rs`. How does JavaScript finish the addition?

```rust
//! Evaluate JavaScript with Wustite.
use boa_engine::{Context, JsResult, Source};

fn main() -> JsResult<()> {
    let mut context = Context::default();
    let result = context.eval(Source::from_bytes(r#"
        const two = 1 + 1;
        const definitelyNotFour = two + "2";
        definitelyNotFour
    "#))?;

    println!("{}", result.display());
    Ok(())
}
```

Run `cargo run` to see `"22"`. The first addition produces a number. The second concatenates strings.

## ⚙️ Command line

[WusRT](wusrt/README.md) runs JavaScript and TypeScript ES modules with the
`wrt` command. Its default Linux x86-64 build enables all three JIT tiers.

```sh
cargo run --locked --release -p wusrt -- run examples/scripts/helloworld.js
```

Run `cargo run --locked -p boa_cli` to open the REPL. The executable is still called `boa`.
Pass the engine feature through Cargo to enable native loops in a script.

```sh
cargo run --locked -p boa_cli --features boa_engine/snakedance -- examples/scripts/helloworld.js
cargo run --locked -p boa_cli -- --help
```

<details>
<summary>🕸️ WebAssembly</summary>

For `wasm32-unknown-unknown`, enable the `js` feature on `boa_engine` and add the following
to `.cargo/config.toml`. WASI and Emscripten handle this automatically.

```toml
[target.wasm32-unknown-unknown]
rustflags = '--cfg getrandom_backend="wasm_js"'
```

See [getrandom's WebAssembly support](https://docs.rs/getrandom/latest/getrandom/index.html#webassembly-support).
The [Boa playground](https://boajs.dev/playground) runs the upstream interpreter.

</details>

## 📦 Crates

| Area               | Workspace crates                                                                                                |
| ------------------ | --------------------------------------------------------------------------------------------------------------- |
| Parsing            | [`boa_parser`](core/parser), [`boa_ast`](core/ast), [`boa_interner`](core/interner)                             |
| Execution          | [`boa_engine`](core/engine) · [bytecode compiler](core/engine/src/bytecompiler) · [JIT](core/engine/src/vm/jit) |
| Memory and strings | [`boa_gc`](core/gc), [`boa_string`](core/string), [`boa_icu_provider`](core/icu_provider)                       |
| Host APIs          | [`boa_runtime`](core/runtime), [`boa_wintertc`](core/wintertc)                                                  |
| CLI and bindings   | [`boa_cli`](cli), [`boa_ffi`](ffi/boa_ffi), [`boa_wasm`](ffi/wasm)                                              |
| Utilities          | [`boa_macros`](core/macros), [`small_btree`](utils/small_btree), [`tag_ptr`](utils/tag_ptr)                     |

## 🔎 Documentation

- [Bytecode compiler](docs/bytecompiler.md) · [Virtual machine](docs/vm.md) · [Object shapes](docs/shapes.md)
- [Structure maps](docs/structure_map.md) · [SnakeDance and tiered compilation](docs/snakedance.md)
- [Debugging](docs/debugging.md) · [Profiling](docs/profiling.md) · [Rust examples](examples)

For API documentation matching your checkout, run `cargo doc --locked -p boa_engine --features snakedance --no-deps --open`.

## 🪚 Contributing

Start with the [contributing guide](CONTRIBUTING.md). For a JIT change, run the focused tests
and exercise both predictable and alternating branches.

```sh
cargo test --locked -p boa_engine --features snakedance --lib vm::jit
cargo run --locked -p boa_engine --features snakedance --example trace_region
```

Send Wustite changes to [this fork](https://github.com/Hunter2030ZeRo/wustite/pulls).
For a miscompiled loop, include the smallest JavaScript example you can find, the Cargo features
you enabled and the results with and without the JIT.

## 💛 Built on Boa

Wustite builds on the work of the [Boa contributors](https://github.com/boa-dev/boa/graphs/contributors).
The [published crates](https://crates.io/crates/boa_engine), [API reference](https://docs.rs/boa_engine/),
[Test262 results](https://boajs.dev/conformance) and [changelog](CHANGELOG.md) describe upstream Boa.
You can meet the Boa community on [Matrix](https://matrix.to/#/#boa:matrix.org) and [Discord](https://discord.gg/tUFFk9Y).

## ⚖️ License

This project is licensed under the [Unlicense](LICENSE-UNLICENSE) or [MIT](LICENSE-MIT) licenses, at your option.
