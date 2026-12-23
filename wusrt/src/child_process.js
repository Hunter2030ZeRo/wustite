(() => {
  // Line-oriented duplex IPC over a fourth stdio descriptor.
  class Events {
    listeners = new Map();
    on(name, fn) {
      if (!this.listeners.has(name)) this.listeners.set(name, []);
      this.listeners.get(name).push(fn);
      return this;
    }
    emit(name, value) {
      for (const cb of this.listeners.get(name) ?? []) cb(value);
    }
  }

  function spawn(file, args, options) {
    if (options?.stdio?.join(",") !== "ignore,ignore,ignore,pipe") {
      throw new TypeError("wrt supports only stdio [ignore, ignore, ignore, pipe]");
    }
    const [id, pid] = __wusrt("spawn", [[file, ...args], true]);
    const child = new Events();
    const pipe = new Events();
    child.pid = pid;
    child.exitCode = null;
    child.stdio = [null, null, null, pipe];
    child.kill = () => __wusrt("kill", [id]);
    pipe.setEncoding = (enc) => {
      if (enc !== "utf8") throw new TypeError("only utf8 IPC is supported");
      return pipe;
    };
    pipe.write = (text) => {
      if (pipe.destroyed) return false;
      try {
        return __wusrt("write", [id, text]);
      } catch (err) {
        pipe.emit("error", err);
        return false;
      }
    };
    pipe.destroy = () => {
      pipe.destroyed = true;
      pipe.listeners.clear();
    };
    __wusrtEvents.child(id, (name, value) => {
      if (name === "exit") {
        child.exitCode = value;
        child.emit(name, value);
      } else pipe.emit(name, value);
    });
    return child;
  }

  globalThis.__wusrtSpawn = spawn;
})();
