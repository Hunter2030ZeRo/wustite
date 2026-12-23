import Events, { EventEmitter, errorMonitor, once, on, listenerCount } from "node:events";
import { createRequire } from "node:module";
if (Events !== EventEmitter || Events !== createRequire(import.meta.url)("events"))
  throw Error("events alias");
const out = [];
class Bus extends EventEmitter {}
const e = new Bus();
const f = (v) => out.push("f" + v);
const key = Symbol("key");
e.once(key, f)
  .prependOnceListener(key, () => out.push("p"))
  .on(key, f);
out.push(
  e.getMaxListeners(),
  listenerCount(e, key),
  e.listeners(key)[1] === f,
  e.rawListeners(key)[1].listener === f,
);
out.push(e.emit(key, 1), e.emit(key, 2), e.off(key, f).emit(key, 3));
e.on("a", () => {
  out.push("a");
  e.off("a", f);
}).on("a", f);
e.emit("a", 4);
e.emit("a", 5);
e.on(errorMonitor, (err) => out.push("monitor" + err.message));
try {
  e.emit("error", new Error("x"));
} catch (err) {
  out.push(err.message);
}
const p = once(e, "data");
e.emit("data", 1, 2);
out.push(await p, e.listenerCount("error"));
const stream = on(e, "data", { close: ["end"] });
e.emit("data", 3);
e.emit("data", 4);
e.emit("end");
for await (const value of stream) out.push(value);
const stop = new AbortController();
const pending = once(e, "cancel", { signal: stop.signal });
stop.abort();
try {
  await pending;
} catch (err) {
  out.push(err.code);
}
out.push(e.listenerCount("cancel"), e.removeAllListeners().eventNames().length);
const c = new Events({ captureRejections: true });
const failure = once(c, "error");
c.on("job", async () => {
  throw new Error("rejected");
});
c.emit("job");
out.push((await failure)[0].message);
console.log(JSON.stringify(out));
