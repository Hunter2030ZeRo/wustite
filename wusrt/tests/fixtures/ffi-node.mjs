import {
  dlopen,
  dlsym,
  dlclose,
  DynamicLibrary,
  types,
  getRawPointer,
  toArrayBuffer,
} from "node:ffi";
const def = { arguments: [types.INT_32], return: types.INT_32 };
const { lib, functions } = dlopen("libc.so.6", { abs: def });
const p = dlsym(lib, "abs");
const strlen = lib.getFunction("strlen", { arguments: [types.STRING], return: types.UINT_64 });
const results = [
  lib instanceof DynamicLibrary,
  typeof p,
  p === lib.getSymbol("abs"),
  lib.getSymbols().abs === p,
  functions.abs.pointer === p,
  lib.toFunction(p, def)(-7),
  lib.functions.abs(-5),
  lib.getFunctions().abs(-3),
  String(strlen("✓abc")),
  typeof strlen(""),
];
const data = new Uint8Array([7, 4, 8, 1]);
const qsort = lib.getFunction("qsort", {
  arguments: ["pointer", "uint64", "uint64", "pointer"],
  return: "void",
});
const read = (p) => new Uint8Array(toArrayBuffer(p, 1))[0];
const compare = lib.registerCallback(
  { arguments: ["pointer", "pointer"], return: "int32" },
  (a, b) => read(a) - read(b),
);
qsort(getRawPointer(data.buffer), 4n, 1n, compare);
results.push(typeof compare, data.join());
lib.unregisterCallback(compare);
dlclose(lib);
let closed = false;
try {
  functions.abs(1);
} catch {
  closed = true;
}
results.push(closed);
console.log(JSON.stringify(results));
