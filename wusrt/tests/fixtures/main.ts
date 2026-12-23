import { Track } from "./modules";
import process, { argv } from "node:process";

const mod = await import("./modules/index.ts");
if (mod.Track !== Track) throw Error("module evaluated twice");
if (argv !== Bun.argv || process.argv[2] !== "--example") throw Error("argv");
if (Bun.stringWidth(new Track("한글").title) !== 4) throw Error("width");
await new Promise((resolve) => setTimeout(resolve, 1));
const req = new Request(new URL("https://example.org/"));
if (req.url !== "https://example.org/") throw Error("Request(URL)");
const abort = new AbortController();
const signal = AbortSignal.any([abort.signal]);
abort.abort();
await new Promise((resolve) => setTimeout(resolve, 1));
if (!signal.aborted) throw Error("linked abort signal");
function count(n: number) {
    let i = 0;
    while (i < n) i++;
    return i;
}
const result = count(250000);
const stats = WusRT.jitStats(count);
if (result !== 250000 || (stats && !stats[0]?.iterations[0]))
    throw Error("counter");
console.log("passed");
