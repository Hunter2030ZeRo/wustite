(() => {
  const { formatWithOptions, inspect } = __builtins.get("util");
  class Console {
    #out;
    #err;
    #options;
    #counts = new Map();
    #timers = new Map();
    #indent = "";
    #step;
    constructor(stdout, stderr) {
      const opts = stdout?.stdout ? stdout : { stdout, stderr };
      this.#out = opts.stdout;
      this.#err = opts.stderr ?? opts.stdout;
      if (typeof this.#out?.write !== "function" || typeof this.#err?.write !== "function")
        throw TypeError("expected writable streams");
      this.#options = opts.inspectOptions ?? {};
      this.#step = " ".repeat(opts.groupIndentation ?? 2);
      for (const method of Object.getOwnPropertyNames(Console.prototype)) {
        if (method !== "constructor") this[method] = this[method].bind(this);
      }
    }
    #write(stream, args) {
      const text = formatWithOptions(this.#options, ...args);
      stream.write(this.#indent + text.replaceAll("\n", "\n" + this.#indent) + "\n");
    }
    log(...args) {
      this.#write(this.#out, args);
    }
    info(...args) {
      this.log(...args);
    }
    debug(...args) {
      this.log(...args);
    }
    error(...args) {
      this.#write(this.#err, args);
    }
    warn(...args) {
      this.error(...args);
    }
    assert(condition, ...args) {
      if (!condition)
        this.error(
          "Assertion failed" +
            (args.length ? ": " + formatWithOptions(this.#options, ...args) : ""),
        );
    }
    dir(obj, options) {
      this.log(inspect(obj, { ...this.#options, customInspect: false, ...options }));
    }
    count(label = "default") {
      const n = (this.#counts.get(label) ?? 0) + 1;
      this.#counts.set(label, n);
      this.log(label + ": " + n);
    }
    countReset(label = "default") {
      this.#counts.delete(label);
    }
    group(...args) {
      if (args.length) this.log(...args);
      this.#indent += this.#step;
    }
    groupCollapsed(...args) {
      this.group(...args);
    }
    groupEnd() {
      this.#indent = this.#indent.slice(this.#step.length);
    }
    time(label = "default") {
      if (!this.#timers.has(label)) this.#timers.set(label, Date.now());
    }
    timeLog(label = "default", ...args) {
      if (this.#timers.has(label))
        this.log(label + ": " + (Date.now() - this.#timers.get(label)) + "ms", ...args);
    }
    timeEnd(label = "default") {
      this.timeLog(label);
      this.#timers.delete(label);
    }
  }
  console.Console = Console;
  __builtins.set("console", console);
})();
