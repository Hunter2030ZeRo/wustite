import { createRequire } from "node:module";
import { dlopen, FFIType } from "wusrt:ffi";
import node from "node:ffi";
const require = createRequire(import.meta.url);
const path = process.argv[2];
function check(ok) {
  if (!ok) throw Error("unexpected FFI result");
}
function rejects(fn, msg) {
  try {
    fn();
  } catch (e) {
    if (String(e).includes(msg)) return;
    throw e;
  }
  throw Error("expected rejection " + msg);
}
check(require("bun:ffi").dlopen === dlopen && require("node:ffi") === node);
const lib = node.dlopen(path, {
  sum64: { arguments: ["int64", "int64"], return: "int64" },
  echo64: { args: ["u64"], returns: "u64" },
  mixed: { args: ["f32", "f64", "i8", "u16"], returns: "f64" },
  invert: { args: ["bool"], returns: "bool" },
  same: { args: ["ptr", "ptr"], returns: "bool" },
  echo: { args: ["cstring"], returns: "cstring" },
  name_ptr: { returns: "ptr" },
  read_byte: { args: ["ptr"], returns: "u8" },
  write_byte: { args: [FFIType.buffer, "u8"] },
});
const f = lib.functions;
check(f.sum64(-9007199254740993n, 2n) === -9007199254740991n);
check(f.echo64(18446744073709551615n) === 18446744073709551615n);
check(f.mixed(1.5, 4, -7, 300) === 299 && f.invert(false));
check(f.echo("한글") === "한글" && f.echo(null) === null);
check(f.read_byte(f.name_ptr()) === 87 && f.same(null, 0n));
const bytes = new Uint8Array([1, 2, 3, 4]);
const view = new DataView(bytes.buffer, 1);
check(f.same(bytes.subarray(1), view) && !f.same(bytes, view));
check(f.write_byte(view, 255) === undefined && bytes.join() === "1,255,3,4");
rejects(() => f.echo64(-1n), "out of range");
rejects(() => f.echo64(2 ** 56), "safe integer");
rejects(() => f.echo64(), "wrong number");
rejects(() => f.write_byte(bytes, 256), "out of range");
rejects(() => f.echo("x\0y"), "nul");
rejects(() => dlopen(path, { echo: { returns: "bad" } }), "unsupported");
rejects(() => dlopen(path, { missing_wrt_symbol: {} }), "missing_wrt_symbol");
lib.lib.close();
lib.close();
rejects(() => f.invert(true), "closed");
console.log("passed");
