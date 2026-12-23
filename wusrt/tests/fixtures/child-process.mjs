import { spawn } from "node:child_process";
import { Buffer } from "node:buffer";

const node = process.argv[2] || "node";
function capture(stream) {
  const chunks = [];
  stream.on("data", (chunk) => chunks.push(chunk));
  return () => Buffer.concat(chunks);
}
function completed(child, event = "close") {
  return new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once(event, (code, signal) => resolve([code, signal]));
  });
}
const child = spawn(
  node,
  [
    "-e",
    `
  const fs=require("node:fs");
  fs.writeSync(2, process.env.MARK + process.cwd());
  fs.writeSync(1, Buffer.alloc(262144, 127));
  process.stdin.pipe(process.stdout);
`,
  ],
  { cwd: "/", env: { MARK: "child" } },
);
const output = capture(child.stdout);
const error = capture(child.stderr);
const result = completed(child);
const order = [];
child.on("spawn", () => order.push("spawn"));
child.on("exit", () => order.push("exit"));
child.on("close", () => order.push("close"));
child.stdin.write(Buffer.alloc(262144, 0x80));
child.stdin.end(Buffer.from([0, 255, 1]));
const values = [
  ...(await result),
  order.join(),
  output().length,
  output()[262143],
  output()[262144],
  output().subarray(-3).toString("hex"),
  error().toString(),
];

const peer = spawn(
  node,
  [
    "-e",
    `
  const fs = require("fs");
  for (const fd of [4,6]) {
    const bytes=Buffer.alloc(3);
    fs.readSync(fd,bytes,0,3,null);
    fs.writeSync(fd,bytes.reverse());
  }
  process.on("message",msg=>{
    process.send({size:msg.text.length,first:msg.text[0]});
    process.send([msg.n, "끝"]);
  });
`,
  ],
  { stdio: ["ignore", "ignore", "inherit", null, "pipe", "ipc", "pipe"] },
);
const done = Promise.all([
  completed(peer, "exit"),
  new Promise((resolve) => peer.once("disconnect", resolve)),
  ...[4, 6].map((fd) => new Promise((resolve) => peer.stdio[fd].once("end", resolve))),
]);
const a = capture(peer.stdio[4]),
  b = capture(peer.stdio[6]);
const messages = [];
let disconnected = 0,
  sent = false;
peer.on("disconnect", () => disconnected++);
peer.on("message", (m) => {
  messages.push(m);
  if (messages.length === 2) peer.disconnect();
});
values.push(peer.connected, peer.stdio[5] === null);
peer.stdio[4].end(Buffer.from([1, 0, 254]));
peer.stdio[6].write(Buffer.from([8, 9, 10]));
peer.send({ text: "가".repeat(19000), n: 17 }, (err) => (sent = !err));
values.push(
  ...(await done)[0],
  a().toString("hex"),
  b().toString("hex"),
  messages,
  peer.connected,
  disconnected,
  sent,
);
const killed = spawn("sleep", ["30"], { stdio: "ignore" });
const stopped = completed(killed);
values.push(killed.kill(), ...(await stopped), killed.killed, killed.signalCode);
console.log(JSON.stringify(values));
