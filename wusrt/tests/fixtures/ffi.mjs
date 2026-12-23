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
const packet = Buffer.from([0, 0, 0]);
f.write_byte(packet.slice(1, 2), 240);
check(packet.toString("hex") === "00f000" && f.read_byte(packet.subarray(1)) === 240);
rejects(() => f.echo64(-1n), "out of range");
rejects(() => f.echo64(2 ** 56), "safe integer");
rejects(() => f.echo64(), "wrong number");
rejects(() => f.write_byte(bytes, 256), "out of range");
rejects(() => f.echo("x\0y"), "nul");
rejects(() => dlopen(path, { echo: { returns: "bad" } }), "unsupported");
rejects(() => dlopen(path, { missing_wrt_symbol: {} }), "missing_wrt_symbol");
const sum = lib.lib.getFunction("variadic_sum", {
  args: ["i32", "i8", "f32", "bool"],
  fixedArgs: 1,
  returns: "double",
});
const wide = lib.lib.toFunction(sum.pointer, {
  args: ["i32", "u16", "f64", "i32"],
  fixedArgs: 1,
  returns: "float64",
});
check(wide(10, 65535, 0.5, -1) === 65544.5 && sum(10, -7, 0.5, true) === 4.5);
check(sum(0, 0, 1.1, false) === Math.fround(1.1));
rejects(() => sum(1, 128, 0, true), "out of range");
for (const fixedArgs of [0, 2, 1.5])
  rejects(() => lib.lib.getFunction("invert", { args: ["bool"], fixedArgs }), "signature");
rejects(() => lib.lib.toFunction(0n, {}), "unknown");
rejects(() => lib.lib.getSymbol("invert\0"), "invalid");
const d = lib.lib;
const call = d.getFunction("call_int", { args: ["pointer", "int"], returns: "int" });
const sig = { arguments: ["int"], return: "int" };
const cb = d.registerCallback(sig, (x) => x + 10);
const outer = d.registerCallback(sig, (x) => call(cb, x) * 2);
check(call(outer, 11) === 42);
const throwing = d.registerCallback(sig, () => {
  throw Error("from callback");
});
rejects(() => call(throwing, 1), "from callback");
const release = d.registerCallback(sig, () => d.unregisterCallback(release));
rejects(() => call(release, 0), "during a callback");
check(call(cb, -16) === -6);
d.unregisterCallback(cb);
rejects(() => d.unregisterCallback(cb), "unknown callback");
let message;
const log = d.registerCallback({ args: ["u8", "pointer", "u32"] }, (level, p, size) => {
  message = level + ":" + Buffer.from(node.toArrayBuffer(p, size)).toString();
});
d.getFunction("call_log", { args: ["pointer"] })(log);
check(message === "3:hi");
const address = node.getRawPointer(packet.buffer) + BigInt(packet.byteOffset);
check(node.getRawPointer(packet.slice(1)) === address + 1n);
check(Buffer.from(node.toArrayBuffer(address, 3)).toString("hex") === "00f000");
rejects(() => node.toArrayBuffer(0n, 1), "invalid native");
const region = d.getFunction("region", { returns: "ptr" })();
const native = new Uint8Array(node.toArrayBuffer(region + 1n, 8, false));
check(node.getRawPointer(native.buffer) === region + 1n);
native[0] = 42;
check(f.read_byte(region + 1n) === 42);
f.write_byte(native, 17);
check(native[0] === 17);
const words = new Uint32Array(native.buffer);
words[0] = 0x12345678;
check(words[0] === 0x12345678);
const alias = node.toArrayBuffer(address + 1n, 2, false);
check(f.same(alias, packet.slice(1)));
const resizable = new ArrayBuffer(4, { maxByteLength: 8 });
const pinned = node.toArrayBuffer(node.getRawPointer(resizable), 4, false);
rejects(() => resizable.resize(8), "cannot move");
check(pinned.byteLength === 4);
rejects(() => node.toArrayBuffer(address + 1n, 3, false), "outside source");
rejects(() => node.toArrayBuffer(0n, 1, false), "invalid native");
lib.lib.close();
rejects(() => wide(0, 0, 0, 0), "closed");
rejects(() => lib.lib.getSymbol("invert"), "closed");
lib.close();
rejects(() => f.invert(true), "closed");
console.log("passed");
