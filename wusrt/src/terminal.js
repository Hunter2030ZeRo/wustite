((host) => {
  const { Readable, Writable } = __builtins.get("stream");
  const { EventEmitter } = __builtins.get("events");
  const initial = host("info");
  const isatty = (fd) => Number.isInteger(fd) && initial.tty[fd] === true;
  class WriteStream extends Writable {
    constructor(fd) {
      super({ autoDestroy: false });
      if (fd !== 1 && fd !== 2) throw RangeError("expected a standard output descriptor");
      this.fd = fd;
      if (isatty(fd)) this.isTTY = true;
      this._refreshSize(initial);
    }
    _refreshSize(info) {
      const [width, height] = info.sizes[this.fd] ?? [];
      const changed = this.columns !== width || this.rows !== height;
      this.columns = width;
      this.rows = height;
      if (changed) this.emit("resize");
      return changed;
    }
    getWindowSize() {
      return [this.columns, this.rows];
    }
    getColorDepth(env = process.env) {
      if (env.NO_COLOR || env.TERM === "dumb") return 1;
      if (/^(truecolor|24bit)$/i.test(env.COLORTERM)) return 24;
      return env.TERM?.includes("256color") ? 8 : 4;
    }
    hasColors(n = 16, env) {
      return 2 ** this.getColorDepth(env) >= n;
    }
    _write(chunk, encoding, callback) {
      const { byteOffset, byteLength, buffer } = chunk;
      host(
        this.fd === 1 ? "stdout" : "stderr",
        byteOffset || byteLength !== buffer.byteLength
          ? buffer.slice(byteOffset, byteOffset + byteLength)
          : buffer,
      );
      callback();
    }
  }
  class ReadStream extends Readable {
    #timer;
    #lastSize = 0;
    isRaw = false;
    constructor(fd) {
      if (fd !== 0) throw RangeError("expected stdin");
      super();
      this.fd = fd;
      if (isatty(fd)) this.isTTY = true;
    }
    setRawMode(flag) {
      host("raw", !!flag);
      this.isRaw = !!flag;
      return this;
    }
    #poll() {
      this.#timer = undefined;
      if (!this.readable || this.isPaused()) return;
      if (this.isTTY && Date.now() - this.#lastSize > 125) {
        this.#lastSize = Date.now();
        const info = host("info");
        if (process.stdout._refreshSize(info)) process.emit("SIGWINCH");
        process.stderr._refreshSize(info);
      }
      const bytes = host("read");
      if (bytes !== undefined) this.push(bytes);
      else this.#timer = setTimeout(() => this.#poll(), 8);
    }
    _read() {
      if (this.#timer === undefined) this.#poll();
    }
    pause() {
      if (this.#timer !== undefined) {
        clearTimeout(this.#timer);
        this.#timer = undefined;
      }
      return super.pause();
    }
    resume() {
      const paused = this.isPaused();
      super.resume();
      if (paused && this.#timer === undefined) this.#timer = setTimeout(() => this.#poll(), 0);
      return this;
    }
  }
  Object.setPrototypeOf(process, EventEmitter.prototype);
  EventEmitter.call(process);
  function hrtime(previous) {
    const now = hrtime.bigint();
    let sec = Number(now / 1000000000n) - (previous?.[0] ?? 0);
    let ns = Number(now % 1000000000n) - (previous?.[1] ?? 0);
    if (ns < 0) {
      sec--;
      ns += 1e9;
    }
    return [sec, ns];
  }
  hrtime.bigint = () => host("clock");
  const rss = () => host("rss");
  const memoryUsage = Object.assign(() => ({ rss: rss() }), { rss });
  Object.assign(process, {
    stdin: new ReadStream(0),
    stdout: new WriteStream(1),
    stderr: new WriteStream(2),
    hrtime,
    memoryUsage,
    nextTick(fn, ...args) {
      queueMicrotask(() => fn(...args));
    },
    uptime() {
      return Number(hrtime.bigint()) / 1e9;
    },
  });
  globalThis.performance ??= { timeOrigin: Date.now(), now: () => Number(hrtime.bigint()) / 1e6 };
  globalThis.setImmediate ??= (fn, ...args) => setTimeout(fn, 0, ...args);
  globalThis.clearImmediate ??= clearTimeout;
  __builtins.set("tty", { isatty, ReadStream, WriteStream });
  __builtins.set("perf_hooks", { performance });
})(__wusrtTerminal);
