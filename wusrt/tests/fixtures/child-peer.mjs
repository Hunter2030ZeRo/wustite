import { spawn } from "node:child_process";
import process from "node:process";

if (process.argv[2] === "peer") {
  if (!process.connected) throw Error("missing parent channel");
  process.on("message", ({ id, data }) => {
    process.send([id, data.length, data[0]]);
    if (id === 2) process.disconnect();
  });
} else {
  const [runtime, script, mode, wrt] = process.argv;
  const binary = mode === "--child-runtime" ? wrt : runtime;
  const peer = spawn(binary, ["run", script, "peer"], {
    stdio: ["ignore", "ignore", "inherit", "ignore", "ipc"],
  });
  const received = [];
  const finished = new Promise((resolve, reject) => {
    peer.on("message", (m) => received.push(m));
    peer.once("close", resolve);
    peer.once("error", reject);
  });
  peer.send({ id: 1, data: "한".repeat(30000) });
  peer.send({ id: 2, data: "done" });
  if (
    (await finished) !== 0 ||
    JSON.stringify(received) !== '[[1,30000,"한"],[2,4,"d"]]' ||
    peer.connected
  )
    throw Error("unexpected JSON IPC result " + JSON.stringify(received));
}
