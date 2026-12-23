(() => {
  const encoder = new TextEncoder();
  const decoder = new TextDecoder("utf-8", { ignoreBOM: true });
  function codec(name) {
    switch (typeof name === "string" && name.toLowerCase()) {
      case "utf-8":
      case "utf8":
        return "utf8";
      case "ucs2":
      case "ucs-2":
      case "utf16le":
      case "utf-16le":
        return "utf16le";
      case "latin1":
      case "binary":
        return "latin1";
      case "ascii":
      case "base64":
      case "base64url":
      case "hex":
        return name.toLowerCase();
    }
  }
  function encoding(name) {
    if (!name) return "utf8";
    const result = codec(name);
    if (!result) throw TypeError("Unknown encoding: " + name);
    return result;
  }
  function encode(text, format) {
    switch (format) {
      case "utf8":
        return encoder.encode(text.toWellFormed());
      case "hex": {
        const valid = text.match(/^[0-9a-f]*/i)[0];
        return Uint8Array.fromHex(valid.slice(0, valid.length - (valid.length % 2)));
      }
      case "base64":
      case "base64url": {
        let data = text
          .split("=", 1)[0]
          .replace(/-/g, "+")
          .replace(/_/g, "/")
          .replace(/[^A-Za-z0-9+/]/g, "");
        if (data.length % 4 === 1) data = data.slice(0, -1);
        return Uint8Array.fromBase64(data);
      }
      default: {
        const wide = format === "utf16le";
        const bytes = new Uint8Array(text.length * (wide ? 2 : 1));
        for (let i = 0, j = 0; i < text.length; i++) {
          const code = text.charCodeAt(i);
          bytes[j++] = code;
          if (wide) bytes[j++] = code >>> 8;
        }
        return bytes;
      }
    }
  }
  function decode(bytes, format) {
    switch (format) {
      case "utf8":
        return decoder.decode(bytes);
      case "hex":
        return bytes.toHex();
      case "base64":
        return bytes.toBase64();
      case "base64url":
        return bytes.toBase64({ alphabet: "base64url", omitPadding: true });
      default: {
        let text = "";
        if (format === "utf16le") {
          for (let i = 0; i + 1 < bytes.length; i += 2)
            text += String.fromCharCode(bytes[i] | (bytes[i + 1] << 8));
        } else {
          const mask = format === "ascii" ? 127 : 255;
          for (const byte of bytes) text += String.fromCharCode(byte & mask);
        }
        return text;
      }
    }
  }
  function checkBytes(bytes) {
    if (!(bytes instanceof Uint8Array)) throw TypeError("expected a Buffer or Uint8Array");
    return bytes;
  }
  function index(n, max = Number.MAX_SAFE_INTEGER) {
    if (!Number.isInteger(n) || n < 0 || n > max) throw RangeError("invalid byte offset or size");
    return n;
  }
  function search(bytes, value, offset, name, reverse) {
    if (typeof offset === "string") {
      name = offset;
      offset = undefined;
    }
    if (typeof value === "number") value = Uint8Array.of(value);
    const pattern = typeof value === "string" ? Buffer.from(value, name) : checkBytes(value);
    let pos = Math.trunc(Number(offset));
    if (Number.isNaN(pos)) pos = reverse ? bytes.length : 0;
    if (pos < 0) pos += bytes.length;
    if (pattern.length === 0) return Math.max(0, Math.min(pos, bytes.length));
    const last = bytes.length - pattern.length;
    pos = reverse ? Math.min(last, pos) : Math.max(pos, 0);
    const stride = codec(name) === "utf16le" ? 2 : 1;
    pos = Math.floor(pos / stride) * stride;
    for (; pos >= 0 && pos <= last; pos += reverse ? -stride : stride) {
      let i = 0;
      while (i < pattern.length && pattern[i] === bytes[pos + i]) i++;
      if (i === pattern.length) return pos;
    }
    return -1;
  }
  class Buffer extends Uint8Array {
    static from(value, offset, length) {
      if (typeof value === "string") {
        const bytes = encode(value, encoding(typeof offset === "string" ? offset : undefined));
        return new Buffer(bytes.buffer, bytes.byteOffset, bytes.byteLength);
      }
      if (value instanceof ArrayBuffer) return new Buffer(value, offset, length);
      if (value?.type === "Buffer" && Array.isArray(value.data)) value = value.data;
      if (
        !value ||
        (typeof value !== "object" && typeof value !== "function") ||
        !(ArrayBuffer.isView(value) || "length" in value || value[Symbol.iterator])
      )
        throw TypeError("expected a string, ArrayBuffer, array or view");
      // Typed array inputs copy elements, including modulo-256 narrowing.
      if (ArrayBuffer.isView(value) && !(value instanceof Uint8Array)) return super.from(value);
      return new Buffer(value);
    }
    static isBuffer(value) {
      return value instanceof Buffer;
    }
    static isEncoding(name) {
      return codec(name) !== undefined;
    }
    static byteLength(value, name) {
      if (ArrayBuffer.isView(value) || value instanceof ArrayBuffer) return value.byteLength;
      if (typeof value !== "string") throw TypeError("expected string or bytes");
      switch (codec(name)) {
        case "latin1":
        case "ascii":
          return value.length;
        case "utf16le":
          return 2 * value.length;
        case "hex":
          return Math.floor(value.length / 2);
        case "base64":
        case "base64url":
          return Math.floor((value.replace(/={1,2}$/, "").length * 3) / 4);
        default:
          return encode(value, "utf8").length;
      }
    }
    static alloc(size, fill, name) {
      const result = new Buffer(index(size));
      if (fill !== undefined) result.fill(fill, 0, result.length, name);
      return result;
    }
    static allocUnsafe(size) {
      return Buffer.alloc(size);
    }
    static allocUnsafeSlow(size) {
      return Buffer.alloc(size);
    }
    static concat(list, total) {
      if (!Array.isArray(list)) throw TypeError("expected an array");
      if (!list.length) return Buffer.alloc(0);
      const result = Buffer.alloc(total ?? list.reduce((n, v) => n + checkBytes(v).length, 0));
      let offset = 0;
      for (const part of list)
        offset += Buffer.prototype.copy.call(checkBytes(part), result, offset);
      return result;
    }
    static compare(a, b) {
      checkBytes(a);
      checkBytes(b);
      for (let i = 0; i < Math.min(a.length, b.length); i++)
        if (a[i] !== b[i]) return Math.sign(a[i] - b[i]);
      return Math.sign(a.length - b.length);
    }
    indexOf(value, offset, name) {
      return search(this, value, offset, name, false);
    }
    lastIndexOf(value, offset, name) {
      return search(this, value, offset, name, true);
    }
    includes(value, offset, name) {
      return this.indexOf(value, offset, name) !== -1;
    }
    equals(other) {
      return Buffer.compare(this, other) === 0;
    }
    compare(other, start = 0, end = other.length, sourceStart = 0, sourceEnd = this.length) {
      return Buffer.compare(
        this.subarray(sourceStart, sourceEnd),
        checkBytes(other).subarray(start, end),
      );
    }
    toJSON() {
      return { type: "Buffer", data: Array.from(this) };
    }
    toString(name, start = 0, end = this.length) {
      return decode(this.subarray(Math.max(0, start), Math.max(0, end)), encoding(name));
    }
    slice(start, end) {
      return this.subarray(start, end);
    }
    copy(target, offset = 0, start = 0, end = this.length) {
      checkBytes(target);
      index(offset);
      index(start, this.length);
      index(end);
      const n = Math.max(0, Math.min(target.length - offset, Math.min(end, this.length) - start));
      if (n) target.set(this.subarray(start, start + n), offset);
      return n;
    }
    fill(value, start = 0, end = this.length, name) {
      if (typeof start === "string") {
        name = start;
        start = 0;
      }
      if (typeof end === "string") {
        name = end;
        end = this.length;
      }
      index(start, this.length);
      index(end, this.length);
      if (typeof value === "string") value = value ? encode(value, encoding(name)) : 0;
      if (!ArrayBuffer.isView(value)) return super.fill(value, start, end);
      const pattern = new Uint8Array(value.buffer, value.byteOffset, value.byteLength).slice();
      if (!pattern.length) throw TypeError("empty fill pattern");
      for (let i = start; i < end; i++) this[i] = pattern[(i - start) % pattern.length];
      return this;
    }
    write(text, offset = 0, length, name) {
      if (typeof text !== "string") throw TypeError("expected a string");
      if (typeof offset === "string") {
        name = offset;
        offset = 0;
      }
      if (typeof length === "string") {
        name = length;
        length = undefined;
      }
      index(offset, this.length);
      const format = encoding(name);
      const data = encode(text, format);
      let n = Math.min(
        data.length,
        index(length ?? this.length, this.length),
        this.length - offset,
      );
      if (format === "utf16le") n -= n % 2;
      if (format === "utf8" && n < data.length) while (n && (data[n] & 192) === 128) n--;
      this.set(data.subarray(0, n), offset);
      return n;
    }
  }

  // DataView enforces the bounds of the current view, including sliced buffers.
  function view(bytes) {
    return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }
  for (const [name, type, width] of [
    ["Int8", "Int8", 1],
    ["UInt8", "Uint8", 1],
    ["Int16", "Int16", 2],
    ["UInt16", "Uint16", 2],
    ["Int32", "Int32", 4],
    ["UInt32", "Uint32", 4],
    ["BigInt64", "BigInt64", 8],
    ["BigUInt64", "BigUint64", 8],
    ["Float", "Float32", 4],
    ["Double", "Float64", 8],
  ]) {
    for (const suffix of width === 1 ? [""] : ["LE", "BE"]) {
      const le = suffix === "LE";
      const signed = name.includes("Int") && !name.includes("UInt");
      const limit = 2 ** (width * 8 - (signed ? 1 : 0));
      const read = function (offset = 0) {
        return view(this)["get" + type](index(offset), le);
      };
      const write = function (value, offset = 0) {
        if (type.includes("Int") || type.includes("Uint")) {
          if (width === 8 && typeof value !== "bigint") throw TypeError("expected BigInt");
          if (value < (signed ? -limit : 0) || value >= limit)
            throw RangeError("integer out of range");
        }
        view(this)["set" + type](index(offset), value, le);
        return offset + width;
      };
      for (const key of new Set([name, name.replace("UInt", "Uint")])) {
        for (const [prefix, fn] of [
          ["read", read],
          ["write", write],
        ])
          Object.defineProperty(Buffer.prototype, prefix + key + suffix, {
            value: fn,
            writable: true,
            configurable: true,
          });
      }
    }
  }
  globalThis.Buffer = Buffer;
  __builtins.set("buffer", { Buffer, atob, btoa });
})();
