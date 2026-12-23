import util, { promisify, callbackify, inspect, format, inherits } from "node:util";
import types from "util/types";
import globalConsole, { Console, log } from "node:console";
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
const out = [
  util === require("util"),
  types === util.types,
  globalConsole === console,
  log === console.log,
];
const ctx = {
  v: 4,
  async plus(n) {
    return this.v + n;
  },
  add(n, done) {
    done(null, n + this.v);
  },
};
out.push(await promisify(ctx.add).call(ctx, 3));
ctx.add[promisify.custom] = async () => 42;
out.push(await promisify(ctx.add)());
out.push(
  await new Promise((resolve, reject) =>
    callbackify(ctx.plus).call(ctx, 2, (e, v) => (e ? reject(e) : resolve(v))),
  ),
);
const fail = callbackify(async () => {
  throw 0;
});
out.push(await new Promise((resolve) => fail((err) => resolve([err.code, err.reason]))));
function A() {}
function B() {}
inherits(B, A);
out.push(B.super_ === A, new B() instanceof A);
const cycle = { name: "a" };
cycle.self = cycle;
out.push(
  inspect(cycle),
  inspect({
    [inspect.custom]() {
      return "test";
    },
  }),
  format("%s %d %i %f %% %j", "ok", "3", "2x", 1.25, { s: "한글" }),
  format("%O", { a: [1, "a"], b: true }),
  util.stripVTControlCharacters("\x1b[32mgreen\x1b[0m"),
);
out.push(
  types.isTypedArray(Buffer.alloc(2)),
  types.isArrayBufferView(new DataView(new ArrayBuffer(2))),
  types.isPromise(Promise.resolve()),
  types.isMap(new Map()),
  types.isNativeError(Error("x")),
);
let stdout = "",
  stderr = "";
const c = new Console({
  stdout: {
    write(s) {
      stdout += s;
    },
    on() {},
    removeListener() {},
  },
  stderr: {
    write(s) {
      stderr += s;
    },
    on() {},
    removeListener() {},
  },
  colorMode: false,
  ignoreErrors: false,
});
const print = c.log;
print("v=%d", 5);
c.group("group");
c.count("n");
c.count("n");
c.groupEnd();
c.warn("warning");
c.assert(false, "bad");
out.push(stdout, stderr);
console.log(JSON.stringify(out));
