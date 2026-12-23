import os, { platform, userInfo, cpus } from "node:os";
import bare from "os";
import { createRequire, isBuiltin, builtinModules } from "node:module";
const require = createRequire(import.meta.url);
function check(v, msg) {
  if (!v) throw Error(msg);
}
check(os === bare && os === require("os") && os === require("node:os"), "identity");
check(isBuiltin("os") && isBuiltin("node:os") && builtinModules.includes("os"), "registry");
check(platform() === process.platform && os.arch() === process.arch && process.pid > 0, "platform");
check(
  os.availableParallelism() > 0 &&
    os.uptime() > 0 &&
    os.freemem() <= os.totalmem() &&
    os.loadavg().length === 3,
  "live",
);
const cpu = cpus()[0];
check(cpu.model && cpu.speed >= 0 && Object.values(cpu.times).every((n) => n >= 0), "cpu");
check(
  os.constants.signals.SIGINT === 2 &&
    os.constants.errno.ENOENT === 2 &&
    os.constants.priority.PRIORITY_NORMAL === 0,
  "constants",
);
check(os.getPriority() === os.getPriority(process.pid), "priority");
if (process.argv[2] === "interfaces") {
  const net = Object.values(os.networkInterfaces()).flat();
  check(
    net.some((n) => n.internal && n.address === "127.0.0.1" && n.cidr === "127.0.0.1/8"),
    "loopback",
  );
}
const binary = userInfo({ encoding: "buffer" });
check(
  Buffer.isBuffer(binary.username) && binary.username.toString() === userInfo().username,
  "userInfo buffer",
);
console.log(
  JSON.stringify([
    os.arch(),
    platform(),
    os.machine(),
    os.type(),
    os.hostname(),
    os.release(),
    os.version(),
    os.endianness(),
    os.EOL,
    os.devNull,
    os.homedir(),
    os.tmpdir(),
    os.totalmem(),
    userInfo().uid,
    userInfo().gid,
    userInfo().username,
    userInfo().shell,
    cpus().length,
    binary.homedir.toString("base64"),
    userInfo({ encoding: "hex" }).username,
  ]),
);
