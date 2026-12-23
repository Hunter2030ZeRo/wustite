"""Compare the same public API probes against the installed Node.js and WusRT."""
import argparse
import json
import subprocess
from pathlib import Path

FIXTURES = Path(__file__).resolve().parent / "fixtures"


def probe(command, case, args):
    output = subprocess.check_output(
        [*command, FIXTURES / f"{case}.mjs", *args], text=True, timeout=30
    )
    return json.loads(output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--node", default="node")
    args = parser.parse_args()
    cases = [("os", ["interfaces"]), ("path", []), ("events", []), ("buffer", [])]
    if subprocess.run([args.node, "-e", "process.exit(require('module').isBuiltin('node:ffi') ? 0 : 1)"]).returncode == 0:
        cases.append(("ffi-node", []))
    else:
        print("ffi-node: skipped, Node.js does not provide node:ffi")
    for case, options in cases:
        reference = probe([args.node, "--no-warnings"], case, options)
        flags = ["--allow-ffi"] if case == "ffi-node" else []
        actual = probe([args.binary.resolve(), "run", *flags], case, options)
        if reference != actual:
            raise AssertionError(f"{case} differs from Node.js")
        print(f"{case}: {len(reference)} values match")


if __name__ == "__main__":
    main()
