import fs, { writeFileSync, readFileSync, statSync } from "node:fs";
import promises, { readFile, appendFile } from "fs/promises";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import path from "node:path";
const require = createRequire(import.meta.url);
const root = process.argv[2];
if (!root || !path.isAbsolute(root)) throw Error("expected temporary directory");
const dir = path.join(root, "work", "sub");
const file = path.join(dir, "한 글");
const url = pathToFileURL(file);
const out = [
  fs === require("fs"),
  fs.promises === promises,
  require("node:fs/promises") === promises,
];
out.push(
  fs.mkdirSync(dir, { recursive: true }) === path.join(root, "work"),
  (await promises.mkdir(dir, { recursive: true })) === undefined,
);
writeFileSync(url, Buffer.from([1, 0, 255, 2]).subarray(1, 3), { flag: "wx", mode: 0o600 });
await appendFile(file, "test");
fs.accessSync(file, fs.constants.R_OK | fs.constants.W_OK);
const s = statSync(Buffer.from(file));
out.push(
  fs.existsSync(file),
  s.isFile(),
  s.size,
  s.mtime instanceof Date,
  s.mode & 0o777,
  (await promises.stat(dir)).isDirectory(),
);
const [binary, hex] = await Promise.all([readFile(url), readFile(file, "hex")]);
out.push(Buffer.isBuffer(binary), hex, binary.equals(readFileSync(file)));
const copy = path.join(dir, "a");
await promises.copyFile(file, copy);
const entries = fs.readdirSync(dir, { withFileTypes: true });
out.push(
  entries.map((e) => [e.name, e.isFile(), e.isSymbolicLink()]),
  await promises.readdir(dir),
  fs.realpathSync.native(file) === file,
);
const callback = (fn, ...args) =>
  new Promise((resolve, reject) => fn(...args, (err, v) => (err ? reject(err) : resolve(v))));
await callback(fs.writeFile, copy, "한글");
out.push(await callback(fs.readFile, copy, "utf8"));
await promises.rename(copy, copy + "2");
out.push(fs.statSync(copy, { throwIfNoEntry: false }) === undefined);
for (const f of [
  () => writeFileSync(file, "oops", { flag: "wx" }),
  () => readFile(copy),
  () => callback(fs.stat, copy),
  () => fs.unlinkSync(copy),
]) {
  try {
    await f();
    throw Error("missing error");
  } catch (e) {
    out.push([e.code, e.syscall, e.errno, e.path === copy]);
  }
}
out.push(readFileSync(file, "hex"));
const h = await promises.open(file, "r+");
const buf = Buffer.alloc(6, 255);
const { bytesRead, buffer } = await h.read(buf, 1, 3, 1);
out.push(h.fd >= 0, bytesRead, buf === buffer, buf.toString("hex"));
out.push((await h.write("ok", 2, "utf8")).bytesWritten, (await h.stat()).size);
await h.truncate(4);
await h.sync();
out.push(await promises.readFile(h, "hex"));
await h.close();
await h.close();
try {
  await h.readFile();
} catch (e) {
  out.push(e.code, h.fd);
}
const w = await promises.open(file, "w");
await w.writeFile(Buffer.from("1234").subarray(1));
const write = w.write(Buffer.from("abcd"), 1, 2, null);
await w.close();
out.push((await write).bytesWritten, readFileSync(file, "utf8"));
const stop = new AbortController();
stop.abort();
for (const operation of [
  () => promises.copyFile(copy + "2", file, fs.constants.COPYFILE_EXCL),
  () => promises.writeFile(file, "unexpected", { signal: stop.signal }),
]) {
  try {
    await operation();
    out.push("unexpected success");
  } catch (err) {
    out.push(err.code);
  }
}
await promises.copyFile(file, file);
out.push(readFileSync(file, "utf8"));
await promises.unlink(file);
await promises.rm(file, { force: true });
fs.rmSync(path.join(root, "work"), { recursive: true });
out.push(!fs.existsSync(dir));
console.log(JSON.stringify(out));
