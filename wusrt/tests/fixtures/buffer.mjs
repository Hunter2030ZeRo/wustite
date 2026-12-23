import api, { Buffer as B } from "node:buffer";
import { createRequire } from "module";
const require = createRequire(import.meta.url);
if (B !== Buffer || api !== require("buffer") || B !== require("node:buffer").Buffer)
  throw Error("identity");
const out = [];
const sample = "A한글🎵\u0000\uFEFF";
for (const name of ["utf8", "utf-16le", "ascii", "binary", "hex", "base64", "base64url"]) {
  const text = name === "hex" ? "ff807f6" : name.startsWith("base64") ? "-_8=" : sample;
  const b = B.from(text, name);
  out.push(b.toString("hex"), b.toString(name), B.byteLength(text, name), B.isEncoding(name));
}
const bytes = B.from("abcdef");
const alias = B.from(bytes.buffer, bytes.byteOffset + 1, 3);
const copy = B.from(alias);
alias.slice(1, 3).fill("z");
out.push(
  bytes.toString(),
  copy.toString(),
  B.isBuffer(alias.subarray(1)),
  bytes.copy(bytes, 2, 0, 4),
  bytes.toString(),
);
const combined = B.concat([B.from([255]), new Uint8Array([1, 2])], 5);
out.push(
  combined,
  combined.equals(B.from(combined.toJSON())),
  B.compare(alias, copy),
  B.from(new Uint16Array([0xfffe])).toString("hex"),
);
const data = B.alloc(26, 0x7f).slice(1, -1);
out.push(
  data.writeInt16BE(-321),
  data.writeUint32LE(4294967295, 2),
  data.writeDoubleBE(-1.125, 6),
  data.writeBigUInt64LE(2n ** 64n - 1n, 14),
);
out.push(
  data.toString("hex"),
  data.readInt16BE(),
  data.readUInt32LE(2),
  data.readDoubleBE(6),
  String(data.readBigUint64LE(14)),
);
const s = B.alloc(6, "a2", "hex");
out.push(
  s.write("a한글", 1, 3),
  s.toString("hex"),
  B.from("00abfZ", "hex").toString("hex"),
  B.from(" \nY WJj", "base64").toString(),
);
for (const fn of [
  () => B.alloc(-1),
  () => B.from("x", "wat"),
  () => s.readInt32LE(3),
  () => s.writeUInt8(256),
  () => s.writeBigInt64LE(-(2n ** 63n) - 1n),
]) {
  try {
    fn();
  } catch (e) {
    out.push(e.name);
    continue;
  }
  throw Error("accepted invalid input");
}
const hay = B.from("ab한cd한");
out.push(
  hay.indexOf("한"),
  hay.lastIndexOf(B.from("한")),
  hay.indexOf("한", -4),
  hay.includes("6364", "hex"),
  hay.indexOf(0x161),
  hay.lastIndexOf("", -1),
);
if (
  copy.toString() !== "bcd" ||
  bytes.toString() !== "ababzz" ||
  out[36] !== "fe" ||
  data.readInt16BE() !== -321 ||
  out.slice(50, 55).join() !== "RangeError,TypeError,RangeError,RangeError,RangeError"
)
  throw Error("binary conversion or bounds");
console.log(JSON.stringify(out));
