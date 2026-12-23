import { stdin, stdout, stderr, hrtime, nextTick } from "node:process";
import { isatty } from "node:tty";
import { performance } from "node:perf_hooks";
if (stdin !== process.stdin || stdout !== process.stdout || stderr !== process.stderr)
  throw Error("identity");
if (stdin.fd !== 0 || stdout.fd !== 1 || stderr.fd !== 2 || !!stdin.isTTY !== isatty(0))
  throw Error("descriptors");
if (typeof hrtime.bigint() !== "bigint" || hrtime()[1] >= 1e9 || !(performance.now() >= 0))
  throw Error("clock");
if (process.argv[2] === "raw") {
  stdin.setRawMode(true);
  stdout.write(stdout.getWindowSize().join("x"));
  throw Error("raw input cleanup");
}
const data = [];
stdin.on("data", (chunk) => data.push(chunk));
await new Promise((ok, fail) => stdin.once("end", ok).once("error", fail));
nextTick(() => stdout.write(Buffer.concat(data)));
