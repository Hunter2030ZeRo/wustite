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
    for case, options in [("os", ["interfaces"]), ("path", []), ("events", [])]:
        reference = probe([args.node], case, options)
        actual = probe([args.binary.resolve(), "run"], case, options)
        if reference != actual:
            raise AssertionError(f"{case} differs from Node.js")
        print(f"{case}: {len(reference)} values match")


if __name__ == "__main__":
    main()
