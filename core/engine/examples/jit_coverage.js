// The public covariance function and five focused workloads. Setup is untimed.
globalThis.coverageCases = (function () {
  const library = typeof module === "object" ? module.exports : globalThis.ss;
  const a = Array.from({ length: 16384 }, (_, i) => ((i * 13) % 67) - 33.5);
  const b = Array.from({ length: 16384 }, (_, i) => ((i * 17) % 61) - 30.5);
  const rows = a.map((price, i) =>
    i % 2 ? { price, count: b[i] } : { count: b[i], price },
  );
  const latin = "axbx".repeat(4096);
  const wide = "가😀나".repeat(4096);

  function dot(a, b) {
    let s = 0;
    for (let i = 0; i < a.length; i++) s += a[i] * b[i];
    return s;
  }
  function total(rows) {
    let s = 0;
    for (let i = 0; i < rows.length; i++) s += rows[i].price * rows[i].count;
    return s;
  }
  function latinCount(text) {
    let n = 0;
    for (let i = 0; i < text.length; i++) if (text[i] === "x") n++;
    return n;
  }
  function wideCount(text) {
    let n = 0;
    for (let i = 0; i < text.length; i++) if (text[i] === "가") n++;
    return n;
  }
  function combine(a, b, fn) {
    let s = 0;
    for (let i = 0; i < a.length; i++) s += fn(a[i], b[i]);
    return s;
  }
  const diff = (x, y) => (x - y) * (x - y);
  return {
    covariance: { fn: library.sampleCovariance, run: () => library.sampleCovariance(a, b) },
    dot: { fn: dot, run: () => dot(a, b) },
    rows: { fn: total, run: () => total(rows) },
    latin: { fn: latinCount, run: () => latinCount(latin) },
    utf16: { fn: wideCount, run: () => wideCount(wide) },
    callback: { fn: combine, run: () => combine(a, b, diff) },
  };
})();
