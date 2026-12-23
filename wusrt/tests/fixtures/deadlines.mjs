const short = AbortSignal.timeout(1);
const long = AbortSignal.timeout(1500);
long.addEventListener("abort", () => console.log("kept alive"));
await new Promise((resolve) => setTimeout(resolve, 25));
if (!short.aborted || long.aborted) throw Error("bad deadline ordering");
console.log(short.reason.name);
