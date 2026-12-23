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
  proc.on("exit", (code) =>
    code === 0 ? resolve(result) : reject(Error("child failed")),
  );
  pipe.write("echo test\n");
});
if (seen !== "echo test\n") throw Error("IPC");
