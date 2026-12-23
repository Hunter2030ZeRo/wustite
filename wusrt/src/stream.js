(() => {
  const { EventEmitter } = __builtins.get("events");
  const { Buffer } = __builtins.get("buffer");

  // Only hold a trailing partial code point or base64 group between writes.
  class StringDecoder {
    #pending = Buffer.alloc(0);
    constructor(encoding = "utf8") {
      if (!Buffer.isEncoding(encoding)) throw TypeError("unknown encoding");
      this.encoding = encoding.toLowerCase().replace("-", "").replace("ucs2", "utf16le");
    }
    write(value) {
      if (typeof value === "string") return value;
      if (!ArrayBuffer.isView(value)) throw TypeError("expected bytes");
      let b = Buffer.from(value.buffer, value.byteOffset, value.byteLength);
      if (this.#pending.length) b = Buffer.concat([this.#pending, b]);
      let n = b.length;
      if (this.encoding === "utf8") {
        let i = n - 1;
        while (i >= 0 && n - i <= 3 && (b[i] & 192) === 128) i--;
        const lead = b[i];
        const size = lead < 194 || lead > 244 ? 1 : lead < 224 ? 2 : lead < 240 ? 3 : 4;
        if (i >= 0 && n - i < size) n = i;
      } else if (this.encoding === "utf16le") {
        n -= n % 2;
        if (n >= 2 && (b[n - 1] & 252) === 216) n -= 2;
      } else if (this.encoding.startsWith("base64")) n -= n % 3;
      this.#pending = Buffer.from(b.subarray(n));
      return b.toString(this.encoding, 0, n);
    }
    end(value) {
      const text = value === undefined ? "" : this.write(value);
      const tail = this.#pending;
      this.#pending = Buffer.alloc(0);
      return text + tail.toString(this.encoding);
    }
  }
  __builtins.set("string_decoder", { StringDecoder });

  class Stream extends EventEmitter {
    destroyed = false;
    closed = false;
    errored = null;
    destroy(err) {
      if (this.destroyed) return this;
      this.destroyed = true;
      this.errored = err ?? null;
      const stream = this;
      const finish = (error) =>
        queueMicrotask(() => {
          if (stream.closed) return;
          stream.closed = true;
          if (error) stream.emit("error", error);
          stream.emit("close");
        });
      if (this._destroy) this._destroy(err ?? null, finish);
      else finish(err);
      return this;
    }
    pipe(dest, options = {}) {
      const data = (chunk) => {
        if (dest.write(chunk) === false) this.pause();
      };
      const drain = () => this.resume();
      const end = () => {
        cleanup();
        if (options.end !== false) dest.end();
      };
      const cleanup = () => {
        this.off("data", data).off("end", end).off("close", cleanup);
        dest.off("drain", drain).off("close", cleanup);
      };
      dest.on("drain", drain).once("close", cleanup);
      this.on("data", data).once("end", end).once("close", cleanup);
      dest.emit("pipe", this);
      return dest;
    }
  }

  class Writable extends Stream {
    #queue = [];
    #writing = false;
    #finishing = false;
    #encoding;
    #decode;
    #autoDestroy;
    writableEnded = false;
    writableFinished = false;
    writableNeedDrain = false;
    writableLength = 0;
    writableCorked = 0;
    constructor(opts = {}) {
      super();
      this.#encoding = opts.defaultEncoding ?? "utf8";
      this.#decode = opts.decodeStrings !== false;
      this.#autoDestroy = opts.autoDestroy !== false;
      this.writableObjectMode = !!opts.objectMode;
      this.writableHighWaterMark = opts.highWaterMark ?? (opts.objectMode ? 16 : 65536);
      if (opts.write) this._write = opts.write;
      if (opts.final) this._final = opts.final;
      if (opts.destroy) this._destroy = opts.destroy;
    }
    get writable() {
      return !this.destroyed && !this.writableEnded;
    }
    cork() {
      this.writableCorked++;
    }
    uncork() {
      if (this.writableCorked) this.writableCorked--;
      this.#pump();
    }
    write(chunk, encoding, callback) {
      if (typeof encoding === "function") {
        callback = encoding;
        encoding = undefined;
      }
      if (!this.writable) {
        const err = Object.assign(Error("write after end"), {
          code: this.writableEnded ? "ERR_STREAM_WRITE_AFTER_END" : "ERR_STREAM_DESTROYED",
        });
        queueMicrotask(() => callback?.(err));
        this.destroy(err);
        return false;
      }
      if (chunk === null) throw TypeError("cannot write null");
      encoding ??= this.#encoding;
      if (!this.writableObjectMode) {
        if (typeof chunk === "string") {
          if (this.#decode) chunk = Buffer.from(chunk, encoding);
        } else if (ArrayBuffer.isView(chunk)) {
          if (!Buffer.isBuffer(chunk))
            chunk = Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
        } else throw TypeError("expected string or bytes");
        if (Buffer.isBuffer(chunk)) encoding = "buffer";
      }
      const length = this.writableObjectMode ? 1 : chunk.length;
      this.writableLength += length;
      this.#queue.push({ chunk, encoding, callback, length });
      this.#pump();
      const ready = this.writableLength === 0 || this.writableLength < this.writableHighWaterMark;
      if (!ready) this.writableNeedDrain = true;
      return ready;
    }
    #pump() {
      if (this.#writing || this.destroyed || this.writableCorked || this.#finishing) return;
      const item = this.#queue.shift();
      if (!item) {
        if (!this.writableEnded) return;
        this.#finishing = true;
        const done = (err) =>
          queueMicrotask(() => {
            if (err) return this.destroy(err);
            if (this.destroyed) return;
            this.emit("prefinish");
            this.writableFinished = true;
            this.emit("finish");
            if (this.#autoDestroy) this.destroy();
          });
        if (this._final) this._final(done);
        else done();
        return;
      }
      this.#writing = true;
      let called = false;
      const done = (err) => {
        if (called) return this.destroy(Error("multiple write callbacks"));
        called = true;
        this.writableLength -= item.length;
        queueMicrotask(() => {
          this.#writing = false;
          if (err) {
            item.callback?.(err);
            for (const other of this.#queue.splice(0)) other.callback?.(err);
            this.writableLength = 0;
            this.destroy(err);
            return;
          }
          if (this.writableNeedDrain && !this.writableLength && !this.writableEnded) {
            this.writableNeedDrain = false;
            this.emit("drain");
          }
          item.callback?.();
          this.#pump();
        });
      };
      try {
        this._write(item.chunk, item.encoding, done);
      } catch (err) {
        done(err);
      }
    }
    end(chunk, encoding, callback) {
      if (typeof chunk === "function") {
        callback = chunk;
        chunk = undefined;
      }
      if (typeof encoding === "function") {
        callback = encoding;
        encoding = undefined;
      }
      if (chunk != null) this.write(chunk, encoding);
      if (callback) this.once("finish", callback);
      this.writableEnded = true;
      this.writableCorked = 0;
      this.#pump();
      return this;
    }
  }

  class Readable extends Stream {
    #queue = [];
    #eof = false;
    #scheduled = false;
    #reading = false;
    #decoder;
    readableEnded = false;
    readableFlowing = null;
    readableLength = 0;
    constructor(opts = {}) {
      super();
      this.readableObjectMode = !!opts.objectMode;
      this.readableHighWaterMark = opts.highWaterMark ?? (opts.objectMode ? 16 : 65536);
      if (opts.read) this._read = opts.read;
      if (opts.destroy) this._destroy = opts.destroy;
      if (opts.encoding) this.setEncoding(opts.encoding);
    }
    get readable() {
      return !this.destroyed && !this.readableEnded;
    }
    static from(source, opts = {}) {
      const iterator = typeof source === "string" || Buffer.isBuffer(source) ? [source] : source;
      const it = iterator[Symbol.asyncIterator]?.() ?? iterator[Symbol.iterator]();
      return new Readable({
        objectMode: true,
        ...opts,
        async read() {
          try {
            const next = await it.next();
            this.push(next.done ? null : await next.value);
          } catch (err) {
            this.destroy(err);
          }
        },
      });
    }
    setEncoding(enc) {
      this.#decoder = new StringDecoder(enc);
      return this;
    }
    pause() {
      this.readableFlowing = false;
      return this;
    }
    isPaused() {
      return this.readableFlowing === false;
    }
    resume() {
      this.readableFlowing = true;
      this.#schedule();
      return this;
    }
    on(name, fn) {
      super.on(name, fn);
      if (name === "data" && this.readableFlowing === null) this.resume();
      if (name === "readable") this.#schedule();
      return this;
    }
    push(chunk, encoding) {
      this.#reading = false;
      if (chunk === null) {
        this.#eof = true;
        chunk = this.#decoder?.end() || null;
      } else if (!this.readableObjectMode) {
        if (typeof chunk === "string") chunk = Buffer.from(chunk, encoding);
        else if (!Buffer.isBuffer(chunk)) chunk = Buffer.from(chunk);
        if (this.#decoder) chunk = this.#decoder.write(chunk);
      }
      if (chunk !== null && (this.readableObjectMode || chunk.length)) {
        this.#queue.push(chunk);
        this.readableLength += this.readableObjectMode ? 1 : chunk.length;
      }
      this.#schedule();
      return !this.#eof && this.readableLength < this.readableHighWaterMark;
    }
    read() {
      if (!this.#queue.length) {
        this.#request();
        return null;
      }
      const value = this.#queue.shift();
      this.readableLength -= this.readableObjectMode ? 1 : value.length;
      this.emit("data", value);
      if (!this.#queue.length) this.#schedule();
      return value;
    }
    #request() {
      if (this.#reading || !this.readable) return;
      if (this.#eof) {
        this.readableEnded = true;
        this.emit("end");
        this.destroy();
      } else if (this._read) {
        this.#reading = true;
        this._read(this.readableHighWaterMark);
      }
    }
    #schedule() {
      if (this.#scheduled) return;
      this.#scheduled = true;
      queueMicrotask(() => {
        this.#scheduled = false;
        if (!this.readable) return;
        if (this.#queue.length) this.emit("readable");
        while (this.readableFlowing && this.readable && this.#queue.length) this.read();
        if (!this.#queue.length && (this.readableFlowing || this.listenerCount("readable")))
          this.#request();
      });
    }
    async *[Symbol.asyncIterator]() {
      while (this.readable) {
        if (this.#queue.length) yield this.read();
        else if (this.#eof) {
          this.#request();
          return;
        } else
          await new Promise((resolve, reject) => {
            const cleanup = () =>
              this.off("readable", wake).off("end", wake).off("close", wake).off("error", fail);
            const wake = () => {
              cleanup();
              resolve();
            };
            const fail = (e) => {
              cleanup();
              reject(e);
            };
            this.on("readable", wake).on("end", wake).on("close", wake).on("error", fail);
          });
      }
      if (this.errored) throw this.errored;
    }
  }
  function finished(s, options, cb) {
    if (typeof options === "function") cb = options;
    const event = s instanceof Writable ? "finish" : "end";
    const cleanup = () => s.off(event, done).off("error", done).off("close", closed);
    const done = (err) => {
      cleanup();
      cb(err);
    };
    const closed = () =>
      done(Object.assign(Error("premature close"), { code: "ERR_STREAM_PREMATURE_CLOSE" }));
    s.once(event, done).once("error", done).once("close", closed);
    if (s.writableFinished || s.readableEnded) queueMicrotask(done);
    else if (s.closed) queueMicrotask(closed);
    return cleanup;
  }
  const promises = {
    finished: (s, opts) =>
      new Promise((resolve, reject) => finished(s, opts, (err) => (err ? reject(err) : resolve()))),
  };
  Object.assign(Stream, { Stream, Writable, Readable, finished, promises });
  __builtins.set("stream", Stream);
  __builtins.set("stream/promises", promises);
})();
