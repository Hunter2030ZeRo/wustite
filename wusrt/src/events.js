(() => {
  const state = new WeakMap();
  const monitor = Symbol("events.errorMonitor");
  const capture = Symbol.for("nodejs.rejection");
  function EventEmitter(options) {
    state.set(this, {
      events: new Map(),
      capture: options?.captureRejections ?? EventEmitter.captureRejections,
    });
  }
  function get(obj) {
    if (!state.has(obj)) EventEmitter.call(obj);
    return state.get(obj);
  }
  function listener(fn) {
    if (typeof fn !== "function") throw new TypeError("listener must be a function");
  }
  function add(target, name, fn, prepend, single) {
    listener(fn);
    const s = get(target);
    if (s.events.has("newListener")) target.emit("newListener", name, fn);
    const list = s.events.get(name) ?? [];
    let callback = fn;
    if (single) {
      let fired = false;
      callback = function (...args) {
        if (fired) return;
        fired = true;
        target.removeListener(name, callback);
        return Reflect.apply(fn, target, args);
      };
      callback.listener = fn;
    }
    if (prepend) list.unshift(callback);
    else list.push(callback);
    s.events.set(name, list);
    return target;
  }
  function setLimit(n) {
    if (typeof n !== "number" || !(n >= 0)) throw RangeError("invalid listener limit");
    get(this).limit = n;
    return this;
  }
  const proto = EventEmitter.prototype;
  Object.assign(proto, {
    on(name, fn) {
      return add(this, name, fn, false, false);
    },
    once(name, fn) {
      return add(this, name, fn, false, true);
    },
    prependListener(name, fn) {
      return add(this, name, fn, true, false);
    },
    prependOnceListener(name, fn) {
      return add(this, name, fn, true, true);
    },
    emit(name, ...args) {
      const s = get(this);
      if (name === "error" && s.events.has(monitor)) this.emit(monitor, ...args);
      const list = s.events.get(name);
      if (!list) {
        if (name === "error")
          throw args[0] instanceof Error
            ? args[0]
            : Object.assign(Error("Unhandled error"), {
                code: "ERR_UNHANDLED_ERROR",
                context: args[0],
              });
        return false;
      }
      // Changes during dispatch apply to the next emit, including nested emits.
      for (const fn of list.slice()) {
        const result = Reflect.apply(fn, this, args);
        if (s.capture && result && typeof result.then === "function") {
          Promise.resolve(result).catch((err) => {
            if (typeof this[capture] === "function") this[capture](err, name, ...args);
            else {
              const old = s.capture;
              try {
                s.capture = false;
                this.emit("error", err);
              } finally {
                s.capture = old;
              }
            }
          });
        }
      }
      return true;
    },
    removeListener(name, fn) {
      listener(fn);
      const events = get(this).events;
      const list = events.get(name);
      if (!list) return this;
      for (let i = list.length - 1; i >= 0; i--) {
        if (list[i] !== fn && list[i].listener !== fn) continue;
        const [removed] = list.splice(i, 1);
        if (!list.length) events.delete(name);
        if (events.has("removeListener"))
          this.emit("removeListener", name, removed.listener ?? removed);
        break;
      }
      return this;
    },
    removeAllListeners(name) {
      const events = get(this).events;
      if (!arguments.length) {
        for (const key of events.keys()) if (key !== "removeListener") this.removeAllListeners(key);
        events.clear();
      } else if (events.has("removeListener")) {
        for (const fn of this.rawListeners(name).reverse()) this.removeListener(name, fn);
      } else events.delete(name);
      return this;
    },
    eventNames() {
      return [...get(this).events.keys()];
    },
    rawListeners(name) {
      return get(this).events.get(name)?.slice() ?? [];
    },
    listeners(name) {
      return this.rawListeners(name).map((fn) => fn.listener ?? fn);
    },
    listenerCount(name, fn) {
      const list = get(this).events.get(name) ?? [];
      return fn === undefined
        ? list.length
        : list.filter((x) => x === fn || x.listener === fn).length;
    },
    setMaxListeners: setLimit,
    getMaxListeners() {
      return get(this).limit ?? EventEmitter.defaultMaxListeners;
    },
  });
  proto.addListener = proto.on;
  proto.off = proto.removeListener;
  function abortError(signal) {
    return Object.assign(new Error("The operation was aborted", { cause: signal.reason }), {
      name: "AbortError",
      code: "ABORT_ERR",
    });
  }
  function observe(target, name, fn) {
    if (typeof target.on === "function") {
      target.on(name, fn);
      return () => target.removeListener(name, fn);
    }
    target.addEventListener(name, fn);
    return () => target.removeEventListener(name, fn);
  }
  function once(target, name, { signal } = {}) {
    return new Promise((resolve, reject) => {
      if (signal?.aborted) throw abortError(signal);
      const remove = [];
      const settle = (fn, value) => {
        for (const off of remove) off();
        fn(value);
      };
      remove.push(observe(target, name, (...args) => settle(resolve, args)));
      if (name !== "error" && target.on)
        remove.push(observe(target, "error", (err) => settle(reject, err)));
      if (signal) remove.push(observe(signal, "abort", () => settle(reject, abortError(signal))));
    });
  }
  function on(target, name, { signal, close = [] } = {}) {
    if (signal?.aborted) throw abortError(signal);
    const values = [],
      waiting = [],
      remove = [];
    let done = false,
      error;
    function stop(err) {
      if (done) return;
      done = true;
      for (const off of remove) off();
      if (err && waiting.length) waiting.shift().reject(err);
      else error = err;
      for (const p of waiting.splice(0)) p.resolve({ done: true, value: undefined });
    }
    remove.push(
      observe(target, name, (...args) => {
        if (waiting.length) waiting.shift().resolve({ value: args, done: false });
        else values.push(args);
      }),
    );
    if (name !== "error" && target.on) remove.push(observe(target, "error", stop));
    for (const end of close) remove.push(observe(target, end, () => stop()));
    if (signal) remove.push(observe(signal, "abort", () => stop(abortError(signal))));
    return {
      [Symbol.asyncIterator]() {
        return this;
      },
      async next() {
        if (values.length) return { value: values.shift(), done: false };
        if (error) {
          const e = error;
          error = undefined;
          throw e;
        }
        if (done) return { value: undefined, done: true };
        return new Promise((resolve, reject) => waiting.push({ resolve, reject }));
      },
      async return() {
        stop();
        values.length = 0;
        return { value: undefined, done: true };
      },
      async throw(err) {
        stop(err);
        throw err;
      },
    };
  }
  Object.assign(EventEmitter, {
    EventEmitter,
    once,
    on,
    errorMonitor: monitor,
    captureRejectionSymbol: capture,
    captureRejections: false,
    defaultMaxListeners: 10,
    getEventListeners: (target, name) => target.listeners(name),
    listenerCount: (target, name, fn) => target.listenerCount(name, fn),
    getMaxListeners: (target) => target.getMaxListeners(),
    setMaxListeners(n, ...targets) {
      if (!targets.length) {
        if (typeof n !== "number" || !(n >= 0)) throw RangeError("invalid listener limit");
        EventEmitter.defaultMaxListeners = n;
      }
      for (const t of targets) t.setMaxListeners(n);
    },
  });
  __builtins.set("events", EventEmitter);
})();
