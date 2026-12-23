import { spawn } from "node:child_process";
const child = Bun.spawn(["printf", "%s", "WusRT"]);
if ((await child.stdout.text()) !== "WusRT" || (await child.exited) !== 0)
  throw Error("child output");
const proc = spawn("sh", ["-c", 'read -r line <&3 && echo "$line" >&3'], {
  stdio: ["ignore", "ignore", "ignore", "pipe"],
});
const seen = await new Promise((resolve, reject) => {
  const pipe = proc.stdio[3];
  let result = "";
  pipe.setEncoding("utf8");
  pipe.on("data", (text) => (result += text));
  pipe.on("error", reject);
  proc.on("close", (code) => (code === 0 ? resolve(result) : reject(Error("child failed"))));
  pipe.write("echo test\n");
});
if (seen !== "echo test\n") throw Error("IPC");

// Exercise concurrent binary channels and the EOF produced by end() without
// relying on Node.js or a newline-based peer.
const binary = spawn("sh", ["-c", "cat <&4 >&6; cat <&6 >&4; cat; printf err >&2"], {
  stdio: ["pipe", "pipe", "pipe", null, "pipe", null, "pipe"],
});
const received = [binary.stdout, binary.stderr, binary.stdio[4], binary.stdio[6]].map((stream) => {
  const chunks = [];
  stream.on("data", (bytes) => chunks.push(bytes));
  return () => Buffer.concat(chunks).toString("hex");
});
const finished = new Promise((resolve, reject) => {
  binary.once("error", reject);
  binary.once("close", resolve);
});
binary.stdin.end(new Uint8Array([128, 0, 255]));
binary.stdio[4].end(Buffer.from([0, 254, 3]));
binary.stdio[6].end("ok");
if ((await finished) !== 0 || received.map((read) => read()).join() !== "8000ff,657272,6f6b,00fe03")
  throw Error("binary IPC or EOF");
const missing = spawn("/no/such/executable");
let failure;
missing.once("error", (error) => (failure = error));
await new Promise((resolve) => missing.once("close", resolve));
if (!(failure instanceof Error) || failure.code !== "ENOENT") throw Error("spawn error");
let rejected = false;
try {
  spawn("true", { stdio: ["ignore", "ignore", "ignore", "ipc", "ipc"] });
} catch (error) {
  rejected = error instanceof TypeError;
}
if (!rejected) throw Error("multiple IPC channels");
