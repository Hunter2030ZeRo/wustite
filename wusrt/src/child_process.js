(() => {
  const Events = __builtins.get("events");
  const { Readable, Writable } = __builtins.get("stream");
  const { Buffer } = __builtins.get("buffer");
  const { StringDecoder } = __builtins.get("string_decoder");
  const signals = __builtins.get("os").constants.signals;
  const host = __wusrt;

  function descriptors(stdio = "pipe") {
    if (typeof stdio === "string") stdio = Array(3).fill(stdio);
    if (!Array.isArray(stdio)) throw TypeError("expected a stdio array or mode");
    const modes = Array.from({ length: Math.max(3, stdio.length) }, (_, fd) => {
      const mode = stdio[fd] ?? (fd < 3 ? "pipe" : "ignore");
      if (mode === "pipe" || mode === "overlapped" || mode === -1) return "pipe";
      if (mode === "ignore") return mode;
      if (fd >= 3 && mode === "ipc") return mode;
      if (fd < 3 && (mode === "inherit" || [0, 1, 2].includes(mode))) return String(mode);
      throw TypeError("unsupported stdio configuration at fd " + fd);
    });
    if (modes.indexOf("ipc") !== modes.lastIndexOf("ipc"))
      throw TypeError("only one IPC channel is allowed");
    return modes;
  }

  // Writable serializes requests until the worker acknowledges write_all.
  // The extra Unix descriptors have independent readable and writable halves.
  function channel(id, fd) {
    let pending;
    function destroy(error, done) {
      host("destroy", [id, fd]);
      done(error);
    }
    const input = fd === 0 ? null : new Readable({ destroy });
    const output =
      fd === 0 || fd >= 3
        ? new Writable({
            autoDestroy: fd === 0,
            write(bytes, encoding, done) {
              if (!host("write", [id, fd, bytes.toString("base64")]))
                return done(Error("closed child pipe"));
              pending = done;
            },
            final(done) {
              host("end", [id, fd]);
              done();
            },
            destroy,
          })
        : null;
    if (input && output) {
      input.write = output.write.bind(output);
      input.end = (...args) => {
        output.end(...args);
        return input;
      };
      for (const key of [
        "writable",
        "writableEnded",
        "writableFinished",
        "writableLength",
        "writableNeedDrain",
      ])
        Object.defineProperty(input, key, { get: () => output[key] });
      for (const name of ["drain", "finish", "error"])
        output.on(name, (...args) => input.emit(name, ...args));
      input.once("close", () => output.destroy());
    }
    const stream = input ?? output;
    return {
      stream,
      event(name, value) {
        if (name === "wrote") {
          const done = pending;
          pending = undefined;
          done?.(value ? Error(value) : undefined);
        } else if (name === "error") stream.destroy(Error(value));
        else if (input && !input.destroyed) {
          if (name === "data") input.push(Buffer.from(value, "base64"));
          if (name === "end") input.push(null);
        }
      },
    };
  }

  function messages(child, pipe) {
    let text = "";
    const decoder = new StringDecoder("utf8");
    let disconnected = false;
    function disconnectedOnce() {
      if (disconnected) return;
      disconnected = true;
      child.connected = false;
      child.emit("disconnect");
    }
    child.connected = true;
    child.send = (message, ...args) => {
      const callback = typeof args.at(-1) === "function" ? args.pop() : undefined;
      if (args[0] != null) throw TypeError("IPC handle passing is unsupported");
      if (!child.connected) {
        const error = Object.assign(Error("Channel closed"), { code: "ERR_IPC_CHANNEL_CLOSED" });
        queueMicrotask(() => (callback ? callback(error) : child.emit("error", error)));
        return false;
      }
      const json = JSON.stringify(message);
      if (json === undefined) throw TypeError("expected a JSON message");
      return pipe.write(json + "\n", callback);
    };
    child.disconnect = () => {
      if (!child.connected) return;
      child.connected = false;
      pipe.end(disconnectedOnce);
    };
    pipe.on("data", (chunk) => {
      text += decoder.write(chunk);
      let i;
      while ((i = text.indexOf("\n")) !== -1) {
        const line = text.slice(0, i);
        text = text.slice(i + 1);
        let value;
        try {
          value = JSON.parse(line);
        } catch (error) {
          pipe.destroy(error);
          return;
        }
        child.emit("message", value);
      }
    });
    pipe.on("error", (error) => child.emit("error", error));
    pipe.on("end", disconnectedOnce);
    pipe.on("close", disconnectedOnce);
  }

  function spawn(file, args, options) {
    if (!Array.isArray(args)) {
      options = args ?? options;
      args = [];
    }
    options ??= {};
    if (typeof file !== "string" || !file || file.includes("\0"))
      throw TypeError("invalid child command");
    if (options.cwd != null && typeof options.cwd !== "string")
      throw TypeError("expected a cwd string");
    if (options.timeout != null && (!Number.isSafeInteger(options.timeout) || options.timeout < 0))
      throw RangeError("invalid timeout");
    if (options.signal != null && !(options.signal instanceof AbortSignal))
      throw TypeError("expected an AbortSignal");
    const argv = [file, ...args.map(String)];
    if (argv.some((x) => x.includes("\0"))) throw TypeError("null byte in child argument");
    const modes = descriptors(options.stdio ?? "pipe");
    const ipc = modes.indexOf("ipc");
    if (ipc >= 0 && options.serialization && options.serialization !== "json")
      throw TypeError("only JSON IPC is supported");
    if (options.detached || options.shell || options.uid != null || options.gid != null)
      throw TypeError("unsupported process options");
    const env =
      options.env == null
        ? null
        : Object.fromEntries(
            Object.entries(options.env)
              .filter(([, v]) => v !== undefined)
              .map(([k, v]) => [k, String(v)]),
          );
    const child = new Events();
    Object.assign(child, {
      exitCode: null,
      signalCode: null,
      connected: false,
      killed: false,
      spawnfile: file,
      spawnargs: argv,
    });
    let id;
    try {
      [id, child.pid] = host("spawn", [argv, modes, options.cwd ?? null, env]);
    } catch (error) {
      const failure = Object.assign(Error(error.message), error, {
        path: file,
        syscall: "spawn " + file,
        spawnargs: argv.slice(1),
      });
      child.kill = () => false;
      queueMicrotask(() => {
        child.exitCode = failure.errno ?? -1;
        child.emit("error", failure);
        child.emit("close", child.exitCode, null);
      });
      return child;
    }
    const channels = modes.map((mode, fd) =>
      mode === "pipe" || mode === "ipc" ? channel(id, fd) : null,
    );
    child.stdio = channels.map((ch, fd) => (fd === ipc ? null : (ch?.stream ?? null)));
    [child.stdin, child.stdout, child.stderr] = child.stdio;
    if (ipc >= 0) messages(child, channels[ipc].stream);
    child.kill = (signal = "SIGTERM") => {
      const ok = host("kill", [id, signal]);
      if (ok && signal !== 0) child.killed = true;
      return ok;
    };
    const kill = () => child.kill(options.killSignal ?? "SIGTERM");
    const timeout = options.timeout ? setTimeout(kill, options.timeout) : undefined;
    const abort = () => {
      if (kill())
        child.emit(
          "error",
          Object.assign(Error("The operation was aborted"), {
            name: "AbortError",
            code: "ABORT_ERR",
            cause: options.signal.reason,
          }),
        );
    };
    if (!options.signal?.aborted) options.signal?.addEventListener("abort", abort, { once: true });
    const aborted = options.signal?.aborted;
    queueMicrotask(() => {
      child.emit("spawn");
      if (aborted) abort();
    });
    __wusrtEvents.child(id, (name, value, fd) => {
      if (name !== "exit" && name !== "close") return channels[fd]?.event(name, value);
      const [code, number] = value;
      const signal =
        number === null
          ? null
          : (Object.keys(signals).find((s) => signals[s] === number) ?? number);
      if (name === "exit") {
        if (timeout !== undefined) clearTimeout(timeout);
        options.signal?.removeEventListener("abort", abort);
        child.exitCode = code;
        child.signalCode = signal;
        child.stdin?.destroy();
        for (const ch of channels) if (ch?.stream.readableFlowing === null) ch.stream.resume();
      }
      queueMicrotask(() => child.emit(name, code, signal));
    });
    return child;
  }
  const parentFd = host("parent");
  if (parentFd !== null) {
    const parent = channel(0, parentFd);
    messages(process, parent.stream);
    // An idle inherited channel should not keep a script alive. Start
    // polling when it has a consumer or an outbound write to flush.
    const active = () =>
      process.listenerCount("message") > 0 ||
      process.listenerCount("disconnect") > 0 ||
      parent.stream.writableLength > 0;
    const watch = () => __wusrtEvents.child(0, parent.event, active);
    process.on("newListener", (name) => {
      if (process.connected && (name === "message" || name === "disconnect")) watch();
    });
    const send = process.send;
    process.send = (...args) => {
      if (process.connected) watch();
      return send(...args);
    };
  }
  globalThis.__wusrtSpawn = spawn;
})();
