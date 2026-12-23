import path, { posix, win32 } from "node:path";
import p from "path/posix";
import w from "node:path/win32";
import { createRequire } from "module";
if (posix !== p || win32 !== w || path !== createRequire(import.meta.url)("path"))
  throw Error("path aliases");
const result = [];
for (const api of [p, w]) {
  for (const s of [
    "",
    "/",
    "//a",
    "...",
    "..",
    ".config",
    ".profile.json",
    "foo/bar/",
    "a.b/c/../x.",
    "a//b.txt",
    "/x/../../y",
    "a\\b.c",
    "C:",
    "C:\\",
    "C:\\foo\\..\\bar",
    "\\\\server\\share\\folder\\file.ext",
    "한 글/.abc.def",
  ]) {
    const r = api.parse(s);
    result.push([
      api.normalize(s),
      api.dirname(s),
      api.basename(s),
      api.basename(s, ".txt"),
      api.extname(s),
      api.isAbsolute(s),
      r,
      api.format(r),
    ]);
  }
  for (const pair of [
    ["/a/b", "../../etc"],
    ["/x", "/x/foo"],
    ["a", "b"],
    ["C:\\A", "c:\\a\\B"],
    ["C:\\a", "D:\\a"],
  ])
    result.push([api.resolve(...pair), api.relative(...pair), api.join(...pair)]);
  result.push(api.format({ dir: "a", name: "b", ext: "js" }));
}
console.log(JSON.stringify(result));
