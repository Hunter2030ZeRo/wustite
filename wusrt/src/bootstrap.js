// Keep native resources alive only while an input listener or child is active.
(() => {
  const host = globalThis.__wusrt;
  const children = new Map();
  let screen;
  let scheduled = false;
  const deadlines = new Map();
  AbortSignal.timeout ??= (ms) => {
    if (!Number.isSafeInteger(ms) || ms < 0)
      throw new RangeError("invalid timeout");
    const controller = new AbortController();
    if (screen) deadlines.set(controller, Date.now() + ms);
    else setTimeout(() => controller.abort(new Error("TimeoutError")), ms);
    return controller.signal;
  };
  function schedule() {
    if (!scheduled && (screen || children.size)) {
      scheduled = true;
      setTimeout(poll, 0);
    }
  }
  function poll() {
    scheduled = false;
    const [event, messages] = host("poll");
    const now = Date.now();
    for (const [controller, deadline] of deadlines)
      if (now >= deadline) {
        deadlines.delete(controller);
        controller.abort(new Error("TimeoutError"));
      }
    if (event && screen) screen(event);
    for (const [id, name, value] of messages) {
      const child = children.get(id);
      if (name === "exit") children.delete(id);
      child?.(name, value);
    }
    schedule();
  }
  function spawn(argv, options = {}) {
    if (options.signal?.aborted) throw options.signal.reason;
    const [id, pid] = host("spawn", [argv, false]);
    let resolve,
      reject,
      output = "";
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
      if (type === "data") output += value;
      if (type === "error") reject(new Error(value));
      if (type === "exit") {
        if (timeout !== undefined) clearTimeout(timeout);
        options.signal?.removeEventListener("abort", kill);
        resolve(value);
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
          return output;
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
    screen(fn) {
      screen = fn;
      if (!fn) deadlines.clear();
      schedule();
    },
    child(id, fn) {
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
