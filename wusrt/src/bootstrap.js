// Poll the host only while child processes are active.
(() => {
  const host = globalThis.__wusrt;
  const children = new Map();
  let scheduled = false;
  let parentActive;
  AbortSignal.timeout ??= (ms) => {
    if (!Number.isSafeInteger(ms) || ms < 0)
      throw new RangeError("invalid timeout");
    const controller = new AbortController();
    host("unrefTimeout", () => {
      const reason = Object.assign(new Error("The operation was aborted due to timeout"), {name: "TimeoutError"});
      controller.abort(reason);
    }, ms);
    return controller.signal;
  };
  function schedule() {
    if (!scheduled && children.size) {
      scheduled = true;
      setTimeout(poll, 4);
    }
  }
  function poll() {
    scheduled = false;
    const messages = host("poll");
    for (const [id, name, value, fd] of messages) {
      const child = children.get(id);
      if (name === "close") children.delete(id);
      child?.(name, value, fd);
    }
    if (children.has(0) && !parentActive()) children.delete(0);
    schedule();
  }
  function spawn(argv, options = {}) {
    if (options.signal?.aborted) throw options.signal.reason;
    const [id, pid] = host("spawn", [
      argv,
      ["ignore", "pipe", "ignore"],
      options.cwd,
      options.env,
    ]);
    let resolve,
      reject,
      output = [];
    const exited = new Promise((ok, fail) => {
      resolve = ok;
      reject = fail;
    });
    const kill = () => host("kill", [id]);
    const timeout = options.timeout
      ? setTimeout(kill, options.timeout)
      : undefined;
    options.signal?.addEventListener("abort", kill);
    children.set(id, (type, value) => {
      if (type === "data") output.push(Buffer.from(value, "base64"));
      if (type === "error") reject(new Error(value));
      if (type === "close") {
        if (timeout !== undefined) clearTimeout(timeout);
        options.signal?.removeEventListener("abort", kill);
        resolve(value[0] ?? -1);
      }
    });
    schedule();
    return {
      pid,
      kill,
      exited,
      stdout: {
        async text() {
          await exited;
          return Buffer.concat(output).toString();
        },
      },
    };
  }
  process.argv = globalThis.__argv;
  delete globalThis.__argv;
  globalThis.WusRT = {
    jitStats: (fn) => host("jitStats", fn),
    argv: process.argv,
    env: process.env,
    stringWidth: (value) => host("width", String(value)),
    which: (name) => host("which", name),
    spawn,
  };
  globalThis.Bun = {
    argv: process.argv,
    env: process.env,
    spawn,
    which: WusRT.which,
    stringWidth: WusRT.stringWidth,
  };
  globalThis.__wusrtEvents = {
    child(id, fn, active) {
      if (id === 0) parentActive = active;
      children.set(id, fn);
      schedule();
    },
  };
})();

// Boa's native Request accepts strings and other Requests. Web libraries also
// pass URL objects. Keep native Request instances for the host fetcher.
globalThis.Request = new Proxy(Request, {
  construct(target, [input, init]) {
    return new target(input instanceof URL ? input.href : input, init);
  },
});
AbortSignal.any ??= (signals) => {
  const controller = new AbortController();
  const listeners = new Map();
  for (const signal of new Set(signals)) {
    const abort = () => {
      controller.abort(signal.reason);
      for (const [src, listener] of listeners)
        src.removeEventListener("abort", listener);
      listeners.clear();
    };
    if (signal.aborted) {
      abort();
      break;
    }
    listeners.set(signal, abort);
    signal.addEventListener("abort", abort);
  }
  return controller.signal;
};
