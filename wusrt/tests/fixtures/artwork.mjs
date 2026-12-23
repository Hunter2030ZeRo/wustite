// Only replace the remote thumbnail response and its network timeout.
import { createRequire } from "node:module";
const entry = WusRT.argv[2];
const require = createRequire(entry);
const emoji = require("emoji-regex");
if (!emoji().test("🙂") || (await import(require.resolve("emoji-regex"))).default !== emoji)
  throw Error("OpenTerMu dependency interop failed");
console.log("ok CommonJS emoji-regex via createRequire and import");
const { Artwork } = await import(entry);
// RGBA PNG, two opaque pixels, red then green.
const png = new Uint8Array([
  137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 1, 8, 6, 0, 0,
  0, 244, 34, 127, 138, 0, 0, 0, 14, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31, 4, 1, 16,
  248, 3, 253, 78, 149, 193, 111, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
]);
const url = "https://fixture.invalid/art.png";
AbortSignal.timeout = () => new AbortController().signal;
let calls = 0;
globalThis.fetch = async (input) => {
  if (input !== url) throw Error("unexpected request");
  calls++;
  return new Response(png, { status: 200, headers: { "content-type": "image/png" } });
};
let refreshed = 0;
const art = new Artwork(() => refreshed++);
try {
  art.get(url, 1);
  for (let i = 0; i < 100 && !refreshed; i++) await new Promise((ok) => setTimeout(ok, 5));
  const image = art.get(url, 1);
  if (
    calls !== 1 ||
    refreshed !== 1 ||
    image.width !== 2 ||
    image.height !== 1 ||
    image.data.join() !== "255,0,0,255,0,255,0,255"
  )
    throw Error(
      "wrong native artwork " + JSON.stringify([calls, refreshed, image.width, image.height]),
    );
  console.log("ok OpenTerMu Artwork with OpenTUI context ABI 2 and native PNG decode");
} finally {
  art.close();
}
