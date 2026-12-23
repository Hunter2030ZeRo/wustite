import crypto, {
  randomBytes,
  randomFillSync,
  randomInt,
  randomUUID,
  timingSafeEqual,
  createHash,
  createHmac,
  hash,
} from "node:crypto";
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
const out = [crypto === require("crypto")];
const key = Buffer.from("prefix-key").subarray(7);
for (const algorithm of ["sha256", "sha384", "sha512"]) {
  const state = createHash(algorithm).update("a").update("62", "hex");
  const copy = state.copy();
  out.push(
    state.update("c").digest("hex"),
    copy.update("d").digest("base64"),
    hash(algorithm, "abc"),
    createHmac(algorithm, key).update("한글").digest("hex"),
  );
  try {
    state.update("d");
    out.push(false);
  } catch {
    out.push(true);
  }
}
const b = Buffer.alloc(10, 42);
out.push(
  randomFillSync(b.subarray(2, 8), 1, 4).length,
  b.slice(0, 3).toString("hex"),
  b.slice(7).toString("hex"),
);
const bytes = randomBytes(32);
out.push(
  Buffer.isBuffer(bytes),
  bytes.length,
  timingSafeEqual(bytes, Buffer.from(bytes)),
  timingSafeEqual(Buffer.from("x"), Buffer.from("y")),
);
try {
  timingSafeEqual(bytes, b);
  out.push(false);
} catch (e) {
  out.push(e.name);
}
const id = randomUUID();
out.push(/^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/.test(id));
out.push(
  randomInt(-7, -6),
  Array.from({ length: 16 }, () => randomInt(-10, 30)).every((v) => v >= -10 && v < 30),
);
const result = await new Promise((resolve, reject) =>
  randomBytes(12, (err, r) => (err ? reject(err) : resolve(r))),
);
out.push(result.length, crypto.getRandomValues(new Uint16Array(3)).byteLength);
console.log(JSON.stringify(out));
