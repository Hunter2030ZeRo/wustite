// Lexical paths: parsing preserves the original spelling while normalization
// and resolution operate on components, independently of the host filesystem.
(() => {
  function string(path) {
    if (typeof path !== "string") throw new TypeError("path must be a string");
    return path;
  }
  function create(win) {
    const sep = win ? "\\" : "/";
    const slash = (c) => c === "/" || (win && c === "\\");
    const canonical = (path) => (win ? string(path).replaceAll("/", "\\") : string(path));
    const equal = (a, b) => (win ? a.toLowerCase() === b.toLowerCase() : a === b);
    function rootOf(path) {
      const s = canonical(path);
      if (win) {
        const unc = /^\\\\([^\\]+)\\+([^\\]+)(\\?)/.exec(s);
        if (unc)
          return { device: "\\\\" + unc[1] + "\\" + unc[2], absolute: true, length: unc[0].length };
        if (/^[a-z]:/i.test(s)) {
          const absolute = slash(s[2]);
          return { device: s.slice(0, 2), absolute, length: absolute ? 3 : 2 };
        }
      }
      return { device: "", absolute: slash(s[0]), length: slash(s[0]) ? 1 : 0 };
    }
    function clean(parts, absolute) {
      const result = [];
      for (const part of parts) {
        if (!part || part === ".") continue;
        if (part === "..") {
          if (result.length && result.at(-1) !== "..") {
            result.pop();
            continue;
          }
          if (absolute) continue;
        }
        result.push(part);
      }
      return result.join(sep);
    }
    function normalize(path) {
      const { device, absolute, length } = rootOf(path);
      let rest = clean(canonical(path).slice(length).split(sep), absolute);
      if (!rest && !absolute) rest = ".";
      if (rest && slash(path.at(-1))) rest += sep;
      return device + (absolute ? sep : "") + rest;
    }
    function join(...paths) {
      const parts = paths.map(string).filter(Boolean);
      let joined = parts.join(sep);
      if (win && !/^[\\/]{2}[^\\/]/.test(parts[0] ?? "")) joined = joined.replace(/^[\\/]+/, "\\");
      return normalize(joined);
    }
    function resolve(...paths) {
      let device = "",
        absolute = false,
        rest = "";
      for (let i = paths.length - 1; i >= -1; i--) {
        let path = i < 0 ? process.cwd() : string(paths[i]);
        if (!path) continue;
        if (i < 0 && device && !equal(device, path.slice(0, 2))) path = device + sep;
        const r = rootOf(path);
        if (device && r.device && !equal(r.device, device)) continue;
        device ||= r.device;
        if (!absolute) {
          rest = canonical(path).slice(r.length) + sep + rest;
          absolute = r.absolute;
        }
        if (absolute && (!win || device)) break;
      }
      return device + (absolute ? sep : "") + clean(rest.split(sep), absolute) || ".";
    }
    function relative(from, to) {
      const a = resolve(from),
        b = resolve(to);
      const left = a.split(sep).filter(Boolean),
        right = b.split(sep).filter(Boolean);
      let i = 0;
      while (i < Math.min(left.length, right.length) && equal(left[i], right[i])) i++;
      if (win && !i && left.length && right.length) return b;
      return [...Array(left.length - i).fill(".."), ...right.slice(i)].join(sep);
    }
    function parse(path) {
      const { length } = rootOf(path);
      const root = path.slice(0, length);
      let end = path.length;
      while (end > length && slash(path[end - 1])) end--;
      let start = end;
      while (start > length && !slash(path[start - 1])) start--;
      const dir = start > length ? path.slice(0, start - 1) : root;
      const base = path.slice(start, end);
      const dot = base.lastIndexOf(".");
      const ext = dot > 0 && base !== ".." ? base.slice(dot) : "";
      return { root, dir, base, ext, name: base.slice(0, base.length - ext.length) };
    }
    function dirname(path) {
      const { dir } = parse(path);
      return !win &&
        dir === "/" &&
        path.startsWith("//") &&
        !path.startsWith("///") &&
        path.length > 2
        ? "//"
        : dir || ".";
    }
    function basename(path, suffix = "") {
      const body = canonical(path);
      const start = win && /^[a-z]:/i.test(body) ? 2 : 0;
      const base = body.slice(start).split(sep).filter(Boolean).at(-1) ?? "";
      if (path === suffix) return "";
      return string(suffix) && base !== suffix && base.endsWith(suffix)
        ? base.slice(0, -suffix.length)
        : base;
    }
    function format(obj) {
      if (!obj || typeof obj !== "object" || Array.isArray(obj))
        throw TypeError("expected path object");
      const dir = obj.dir || obj.root || "";
      const ext = obj.ext || "";
      const base = obj.base || (obj.name || "") + (ext && !ext.startsWith(".") ? "." : "") + ext;
      return dir + (dir && dir !== obj.root ? sep : "") + base;
    }
    function toNamespacedPath(path) {
      if (!win || typeof path !== "string" || !path) return path;
      const abs = resolve(path);
      if (/^\\\\[^.?]/.test(abs)) return "\\\\?\\UNC\\" + abs.slice(2);
      if (/^[a-z]:\\/i.test(abs)) return "\\\\?\\" + abs;
      return path;
    }
    return {
      sep,
      delimiter: win ? ";" : ":",
      normalize,
      resolve,
      relative,
      join,
      parse,
      format,
      dirname,
      basename,
      extname: (p) => parse(p).ext,
      isAbsolute: (p) => rootOf(p).absolute,
      toNamespacedPath,
    };
  }
  const posix = create(false),
    win32 = create(true);
  for (const api of [posix, win32]) Object.assign(api, { posix, win32 });
  __builtins.set("path", process.platform === "win32" ? win32 : posix);
  __builtins.set("path/posix", posix);
  __builtins.set("path/win32", win32);
})();
