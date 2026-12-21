"""Run from the workspace root with paths to the interpreter and JIT executables."""

import csv
import os
import subprocess
import sys

interpreter, jit = sys.argv[1:]
backends = ["interpreter", "snakedance", "cranelift", "llvm"]
writer = csv.writer(sys.stdout, lineterminator="\n")
checksums = {}
header = None
for round_id in range(8):
    # Rotate the first process and reverse order in the second half.
    order = backends if round_id < 4 else backends[::-1]
    start = round_id % len(order)
    for name in order[start:] + order[:start]:
        exe = interpreter if name == "interpreter" else jit
        output = subprocess.check_output(
            [exe], env=dict(os.environ, WUSTITE_NUMBER_BACKEND=name), text=True
        )
        columns, *rows = csv.reader(output.splitlines())
        if header is None:
            header = columns
            writer.writerow(["round", "backend", *columns])
        if columns != header or len({row[0] for row in rows}) != 10 or len(rows) != 10:
            raise ValueError(f"Unexpected output for {name}")
        for row in rows:
            case, checksum = row[0], row[-1]
            if checksums.setdefault(case, checksum) != checksum or len(checksums) > 10:
                raise ValueError(f"Result mismatch for {name} on {case}")
            counts = list(map(int, row[-4:-1]))
            if name == "interpreter":
                if any(counts):
                    raise ValueError("Interpreter ran native code")
            elif case not in {"properties/access", "strings/concat"}:
                actual = counts[backends.index(name) - 1]
                if sum(counts) != actual or float(row[4]) < 99 or int(row[6]):
                    raise ValueError(f"Unexpected coverage for {name} on {case}")
            elif any(counts):
                raise ValueError(f"Unexpected native code for {case}")
            writer.writerow([round_id + 1, name, *row])
        sys.stdout.flush()
        print(f"Round {round_id + 1} {name} verified", file=sys.stderr)
