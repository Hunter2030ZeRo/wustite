((host) => {
  function block(value) {
    if (value instanceof ArrayBuffer) return value;
    if (!ArrayBuffer.isView(value)) throw TypeError("expected bytes");
    const { buffer, byteOffset, byteLength } = value;
    if (!byteOffset && byteLength === buffer.byteLength) return buffer;
    return buffer.slice(byteOffset, byteOffset + byteLength);
  }
  function input(value, enc) {
    return block(typeof value === "string" ? Buffer.from(value, enc) : value);
  }
  class Digest {
    #state;
    constructor(state) {
      this.#state = state;
    }
    update(data, encoding) {
      if (!(typeof data === "string" || ArrayBuffer.isView(data)))
        throw TypeError("expected text or bytes");
      host("update", this.#state, input(data, encoding));
      return this;
    }
    digest(encoding) {
      const bytes = Buffer.from(host("digest", this.#state).buffer);
      return !encoding || encoding === "buffer" ? bytes : bytes.toString(encoding);
    }
    static clone(hash) {
      return host("copy", hash.#state);
    }
  }
  class Hash extends Digest {
    copy() {
      return new Hash(Digest.clone(this));
    }
  }
  const getHashes = () => ["sha256", "sha384", "sha512"];
  const algorithm = (name) => name.toLowerCase().replace(/^sha-/, "sha");
  const createHash = (name) => new Hash(host("create", algorithm(name)));
  const createHmac = (name, key, options) =>
    new Digest(host("create", algorithm(name), input(key, options?.encoding)));
  const hash = (name, data, output = "hex") =>
    createHash(name)
      .update(data)
      .digest(typeof output === "object" ? (output.outputEncoding ?? "hex") : output);
  const timingSafeEqual = (a, b) => host("equal", block(a), block(b));
  function check(n, max) {
    if (!Number.isSafeInteger(n) || n < 0 || n > max) throw RangeError("invalid size");
    return n;
  }
  function randomFillSync(view, offset = 0, size) {
    const buffer = view instanceof ArrayBuffer ? view : view?.buffer;
    if (!(buffer instanceof ArrayBuffer)) throw TypeError("expected bytes");
    const unit = view.BYTES_PER_ELEMENT ?? 1;
    const start = check(offset, view.byteLength / unit) * unit;
    const length =
      size === undefined
        ? view.byteLength - start
        : check(size, (view.byteLength - start) / unit) * unit;
    if (length === buffer.byteLength) host("random", buffer);
    else {
      const block = new ArrayBuffer(length);
      host("random", block);
      new Uint8Array(buffer, (view.byteOffset ?? 0) + start, length).set(new Uint8Array(block));
    }
    return view;
  }
  function invoke(fn, cb) {
    if (cb === undefined) return fn();
    if (typeof cb !== "function") throw TypeError("expected callback");
    Promise.resolve()
      .then(fn)
      .then(
        (value) => cb(null, value),
        (err) => cb(err),
      );
  }
  function randomBytes(size, callback) {
    check(size, 2147483647);
    return invoke(() => randomFillSync(Buffer.alloc(size)), callback);
  }
  function randomFill(view, offset, size, callback) {
    if (typeof offset === "function") {
      callback = offset;
      offset = 0;
      size = undefined;
    }
    if (typeof size === "function") {
      callback = size;
      size = undefined;
    }
    if (typeof callback !== "function") throw TypeError("expected callback");
    return invoke(() => randomFillSync(view, offset, size), callback);
  }
  function randomInt(min, max, callback) {
    if (max === undefined || typeof max === "function") {
      callback = max;
      max = min;
      min = 0;
    }
    const span = max - min;
    const domain = 2 ** 48;
    if (!Number.isSafeInteger(min) || !Number.isSafeInteger(max) || span <= 0 || span >= domain)
      throw RangeError("invalid range");
    return invoke(() => {
      const bytes = Buffer.alloc(6);
      const limit = domain - (domain % span);
      let n;
      do {
        randomFillSync(bytes);
        n = bytes.readUInt32BE() * 65536 + bytes.readUInt16BE(4);
      } while (n >= limit);
      return min + (n % span);
    }, callback);
  }
  function randomUUID() {
    const b = randomBytes(16);
    b[6] = (b[6] & 15) | 64;
    b[8] = (b[8] & 63) | 128;
    const h = b.toString("hex");
    return [h.slice(0, 8), h.slice(8, 12), h.slice(12, 16), h.slice(16, 20), h.slice(20)].join("-");
  }
  function getRandomValues(view) {
    if (
      !ArrayBuffer.isView(view) ||
      view instanceof DataView ||
      view instanceof Float32Array ||
      view instanceof Float64Array
    )
      throw TypeError("expected an integer typed array");
    check(view.byteLength, 65536);
    return randomFillSync(view);
  }
  const webcrypto = { getRandomValues, randomUUID };
  globalThis.crypto ??= webcrypto;
  __builtins.set("crypto", {
    getHashes,
    createHash,
    createHmac,
    hash,
    timingSafeEqual,
    randomFill,
    randomFillSync,
    randomBytes,
    randomUUID,
    randomInt,
    getRandomValues,
    webcrypto,
  });
})(__wusrtCrypto);
