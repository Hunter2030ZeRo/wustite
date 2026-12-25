"""Exercise all three x64 batch emitters using the probe_records example."""
import argparse
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory

from compare_memory import cases, environment, phase_cases

TIERS = ("snakedance", "graviton", "inferno")
KINDS = {"Int8": -12, "Uint8": 251, "Uint8Clamped": 250, "Int16": -16000,
         "Uint16": 61000, "Int32": -500000, "Uint32": 4294967295,
         "Float32": -1.25, "Float64": 1.375}


def scripts():
    for name in ("objects", "objects-wide"):
        source, expected = cases()[name]
        yield name, source, expected, ("stores", "reads")
        yield name + "-function", source, expected, ("stores", "reads")
    for name in ("typed-read", "typed-scan"):
        source, expected, setup = phase_cases()[name]
        yield name, setup + source, expected, ("typed",)
    for kind, value in KINDS.items():
        for stride in (3, 17):
            steps = 10000 // stride
            source = f"""
                const buffer = new ArrayBuffer(100000);
                const data = new {kind}Array(buffer, 16, 10001);
                data.fill({value});
                data[{steps * stride}] = 3;
                let check = 1;
                for (let i = 0; i < data.length; i += {stride}) check += data[i];
            """
            yield f"{kind}-{stride}", source, steps * value + 4, ("typed",)


def verify(binary, path, tier):
    env = environment()
    env["WUSTITE_NUMBER_BACKEND"] = tier
    for name, source, expected, required in scripts():
        if name.endswith("-function"):
            env["PROBE_FUNCTION"] = "1"
        else:
            env.pop("PROBE_FUNCTION", None)
        path.write_text(source + f'\nif (check !== {expected}) throw Error("checksum"); check;')
        result = subprocess.check_output([binary, path], env=env, text=True, timeout=30)
        totals = {}
        for key in required:
            label = {"typed": "typed reads", "stores": "record stores", "reads": r"\] reads"}[key]
            counts = [0, 0, 0]
            for match in re.findall(label + r" \[(\d+), (\d+), (\d+)\]", result):
                counts = [count + int(n) for count, n in zip(counts, match)]
            total = counts[TIERS.index(tier)]
            if not total or sum(counts) != total:
                raise RuntimeError(f"{tier}/{name} did not use the requested {key} kernel\n{result}")
            totals[key] = total
        print(tier, name, *(totals.get(key, 0) for key in ("stores", "reads", "typed")), sep=",")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("probe", type=Path, help="probe_records built with jit,jit-number-bench,gc-stats")
    args = parser.parse_args()
    print("tier,case,record_stores,record_reads,typed_reads")
    with TemporaryDirectory() as directory:
        for tier in TIERS:
            verify(args.probe.resolve(), Path(directory) / "probe.js", tier)

