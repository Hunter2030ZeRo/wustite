"""Run from the workspace root. Use --ablate to compare a previous SnakeDance build."""

import csv
import os
import subprocess
import sys

ablate = sys.argv[1] == "--ablate"
baseline, jit = sys.argv[2:] if ablate else sys.argv[1:]
tiers = ["snakedance", "graviton", "inferno"]
backends = (["previous", "no_inline"] if ablate else ["interpreter"]) + tiers
call_cases = {"properties/access", "callback", "rows/callback"}
writer = csv.writer(sys.stdout, lineterminator="\n")
checksums = {}
header = None
for round_id in range(2 * len(backends)):
    # Rotate the first process and reverse order in the second half.
    order = backends if round_id < len(backends) else backends[::-1]
    start = round_id % len(order)
    for name in order[start:] + order[:start]:
        exe = baseline if name == backends[0] else jit
        backend = name if name in tiers else "snakedance"
        env = dict(os.environ, WUSTITE_NUMBER_BACKEND=backend, WUSTITE_MAP_STATS="1")
        for key in ["WUSTITE_NO_INLINE", "WUSTITE_DUMP"]:
            env.pop(key, None)
        if name == "no_inline":
            env["WUSTITE_NO_INLINE"] = "1"
        run = subprocess.run([exe], env=env, text=True, capture_output=True)
        if run.returncode:
            sys.stderr.write(run.stderr)
            run.check_returncode()
        columns, *rows = csv.reader(run.stdout.splitlines())
        maps = {case: sizes for case, *sizes in csv.reader(run.stderr.splitlines())}
        if header is None:
            header = columns
            writer.writerow(["round", "backend", *columns, "map_bytes", "instructions", "sites"])
        if columns != header or len({row[0] for row in rows}) != 13 or len(rows) != 13:
            raise ValueError(f"Unexpected output for {name}")
        for row in rows:
            case, checksum = row[0], row[-1]
            if checksums.setdefault(case, checksum) != checksum or len(checksums) > 13:
                raise ValueError(f"Result mismatch for {name} on {case}")
            counts = list(map(int, row[-4:-1]))
            fallback = (
                name == "interpreter"
                or case == "strings/concat"
                or (name in {"previous", "no_inline"} and case in call_cases)
                or (name == "previous" and case == "remainder")
            )
            if fallback:
                if any(counts):
                    raise ValueError(f"Unexpected native code for {name} on {case}")
            else:
                actual = counts[tiers.index(backend)]
                if sum(counts) != actual or float(row[4]) < 99 or int(row[6]):
                    raise ValueError(f"Unexpected coverage for {name} on {case}")
            sizes = ["", "", ""] if name == "interpreter" else maps[case]
            writer.writerow([round_id + 1, name, *row, *sizes])
        sys.stdout.flush()
        print(f"Round {round_id + 1} {name} verified", file=sys.stderr)
