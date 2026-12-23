"""Cross-process Inferno smoke test. Pass the release inferno_aot executable."""

import argparse
import csv
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory


CASES = {
    "count": "(function(n){let i=0;while(i<n)i++;return i;})",
    "branch": "(function(n){let x=0;for(let i=0;i<n;i++){if(x<10)x++;else x=0;}return x;})",
    "ema": "(function(n){let x=0.75;for(let i=0;i<n;i++)x=x*0.99+i*0.01;return x;})",
    "array": "(function(n){let a=[1,2],s=0;for(let i=0;i<n;i++)s+=a[i%2];return s})",
    "typed": "(function(n){let a=new Uint16Array([1,2,3,4]),s=0;for(let i=0;i<n;i++)s+=a[i%4];return s})",
    "rows": "(function(n){let a=[{x:1},{x:2}],s=0;for(let i=0;i<n;i++)s+=a[i%2].x;return s})",
    "field": "(function(n){let o={x:3},s=0;for(let i=0;i<n;i++)s+=o.x;return s})",
    "sign": "(function(n){let s=0;for(let i=0;i<n;i++)s+=Math.sign(i-47);return s})",
    "clz32": "(function(n){let s=0;for(let i=0;i<n;i++)s+=Math.clz32(i);return s})",
    "sqrt": "(function(n){let s=0;for(let i=0;i<n;i++)s+=Math.sqrt(i);return s})",
    "min": "(function(n){let s=0;for(let i=0;i<n;i++)s+=Math.min(i,20);return s})",
    "code": "(function(n){let a='가나다라',s=0;for(let i=0;i<n;i++)s+=a.charCodeAt(i%4);return s})",
    "unit": "(function(n){let a='hello',s=0;for(let i=0;i<n;i++)if(a.charAt(i%5)==='l')s++;return s})",
    "andn": "(function(n){let s=0;for(let i=0;i<n;i++)s+=~i & n;return s})",
    "shifts": "(function(n){let s=0;for(let i=0;i<n;i++)s+=(-17>>>i)+(i<<i)+(-123>>i);return s})",
    "bits": "(function(n){let s=0;for(let i=0;i<n;i++)s=(s+i)&65535;return s;})",
}


def run(binary, *args):
    output = subprocess.check_output([binary, *args], text=True)
    return dict(re.findall(r"(\w+)=(\[[^\]]+\]|\S+)", output))


def measure(binary, directory, rounds):
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(
        [
            "round",
            "case",
            "bytes",
            "compile_ns",
            "load_ns",
            "aot_call_ns",
            "jit_call_ns",
            "interpret_ns",
            "result",
        ]
    )
    n = 150_000
    for name, src in CASES.items():
        path = directory / (name + ".js")
        path.write_text(src, encoding="utf-8")
        for i in range(rounds):
            image = directory / f"{name}-{i}.aot"
            built = run(binary, "compile", path, image)
            # Each invocation starts a new VM. Only load our own freshly
            # generated image in this private temporary directory.
            modes = ["interpret", "jit", "run-trusted"]
            offset = i % len(modes)
            data = {}
            for mode in modes[offset:] + modes[:offset]:
                args = [image] if mode == "run-trusted" else []
                data[mode] = run(binary, mode, path, *args, str(n))
            ref, jit, aot = (data[m] for m in modes)
            if not (ref["result"] == jit["result"] == aot["result"]):
                raise ValueError(f"result mismatch for {name}: {data}")
            if (
                ref["iterations"] != "[0, 0, 0]"
                or jit["iterations"] == "[0, 0, 0]"
                or aot["aot"] != "true"
                or aot["jit_ns"] != "[0, 0, 0]"
                or aot["iterations"] != "[0, 0, 149997]"
                or aot["bailouts"] != "0"
            ):
                raise ValueError(f"unexpected execution for {name}: {data}")
            writer.writerow(
                [
                    i + 1,
                    name,
                    built["bytes"],
                    built["compile_ns"],
                    aot["load_ns"],
                    aot["call_ns"],
                    jit["call_ns"],
                    ref["call_ns"],
                    ref["result"],
                ]
            )
        mismatch = directory / "different.js"
        mismatch.write_text(
            CASES["ema" if name == "count" else "count"], encoding="utf-8"
        )
        rejected = subprocess.run(
            [binary, "run-trusted", mismatch, image, str(n)],
            capture_output=True,
            text=True,
            check=False,
        )
        if rejected.returncode == 0 or "Mismatch" not in rejected.stderr:
            raise ValueError(f"expected an incompatible block error: {rejected}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--rounds", type=int, default=9)
    options = parser.parse_args()
    if options.rounds < 1:
        parser.error("--rounds must be positive")
    with TemporaryDirectory() as tmp:
        measure(options.binary.resolve(), Path(tmp), options.rounds)
