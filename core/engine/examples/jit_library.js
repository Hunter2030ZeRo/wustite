// Shared driver for Wustite, Node, jsc and the SpiderMonkey shell.
// Each host loads the same unmodified UMD bundle before this script.
(function () {
  const library = typeof module === "object" ? module.exports : globalThis.ss;
  const now =
    typeof monotonicMillis === "function"
      ? monotonicMillis
      : () => performance.now();
  const data = Array.from({ length: 16384 }, (_, i) => (((i * 37) % 101) - 50) / 7);
  const factors = Array.from({ length: 16384 }, (_, i) => 1 + ((i % 7) - 3) / 4096);
  const extra = globalThis.coverageCases;
  const names = extra ? Object.keys(extra) : ["sumSimple", "sum", "rootMeanSquare", "max", "min", "product"];
  const bits = new DataView(new ArrayBuffer(8));
  const rows = [];

  for (const name of names) {
    const f = extra ? extra[name].run : library[name];
    const input = name === "product" ? factors : data;
    const results = new Float64Array(64);
    const start = now();
    const expected = f(input);
    const first = Math.round((now() - start) * 1e6);
    if (!Number.isFinite(expected)) throw new Error(name);
    bits.setFloat64(0, expected);
    const checksum = bits.getBigUint64(0).toString(16).padStart(16, "0");
    const batches = [];
    // Discard the first batch for warmup. Store every result during the
    // timed loop and verify it before starting the next batch.
    for (let b = 0; !globalThis.referenceOnly && b <= 11; ++b) {
      const t = now();
      for (let i = 0; i < results.length; ++i) {
        results[i] = f(input);
      }
      const elapsed = Math.round((now() - t) * 1e6);
      for (const value of results) {
        if (!Object.is(value, expected)) throw new Error(name + " changed");
      }
      if (b > 0) batches.push(elapsed);
    }
    rows.push({ name, first, checksum, calls: results.length, batches });
  }
  const output = JSON.stringify(rows);
  if (typeof print === "function") print(output);
  else if (typeof console === "object") console.log(output);
  return output;
})();
