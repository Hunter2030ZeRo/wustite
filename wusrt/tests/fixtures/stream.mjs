import Stream, { Writable, Readable } from "node:stream";
import { finished } from "stream/promises";
import { StringDecoder } from "node:string_decoder";
import { once } from "node:events";
const results = [Stream.Writable === Writable, Stream.promises.finished === finished];
for (const name of ["utf8", "utf16le", "base64"]) {
  const decoder = new StringDecoder(name);
  const data = Buffer.from("한a🎵", name === "base64" ? "utf8" : name);
  const parts = [];
  for (const byte of data) parts.push(decoder.write(Buffer.from([byte])));
  parts.push(decoder.end());
  results.push(parts.join(""));
}
const chunks = [];
class Sink extends Writable {
  _write(chunk, enc, cb) {
    chunks.push([chunk.toString(), enc]);
    queueMicrotask(cb);
  }
  _final(cb) {
    chunks.push("end");
    cb();
  }
}
const w = new Sink({ highWaterMark: 2 });
results.push(w.write("ab"));
await once(w, "drain");
results.push(w.writableLength);
const done = finished(w);
Readable.from(["c", Buffer.from("d")]).pipe(w);
await done;
results.push(chunks, w.writableFinished);
const values = [];
for await (const v of Readable.from([1, 2, 3])) values.push(v);
results.push(values);
const broken = new Writable({
  write(c, e, cb) {
    cb(Error("fail"));
  },
});
const failed = finished(broken);
broken.end("stop");
try {
  await failed;
} catch (e) {
  results.push(e.message);
}
console.log(JSON.stringify(results));
