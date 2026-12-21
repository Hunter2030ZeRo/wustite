"""Run on one CPU. Compare four fresh processes per round in balanced order."""

import csv
import os
import subprocess
import sys

exe = sys.argv[1]
pairs = int(sys.argv[2]) if len(sys.argv) > 2 else 20
writer = csv.writer(sys.stdout, lineterminator="\n")
expected = {}
checksums = {}
header = None
compare = (
    "iterations",
    "exits",
    "bailouts",
    "inlined",
    "code",
    "warm_code",
    "warm_iterations",
    "checksum",
)
for pair in range(1, pairs + 1):
    modes = ("direct", "eager", "selective", "adaptive")
    order = [modes[(pair - 1 + i) % 4] for i in (0, 1, 3, 2)]
    for order_id, mode in enumerate(order):
        env = dict(os.environ, WUSTITE_MAP=mode)
        result = subprocess.check_output([exe, "--map-ablation"], env=env, text=True)
        reader = csv.DictReader(result.splitlines())
        if header is None:
            header = reader.fieldnames
            writer.writerow(["pair", "order", "mode", *header])
        assert header == reader.fieldnames
        seen = set()
        for row in reader:
            key = (row["case"], row["sample"])
            assert key not in seen
            seen.add(key)
            evidence = tuple(row[k] for k in compare)
            if checksums.setdefault(key, row["checksum"]) != row["checksum"]:
                raise ValueError((pair, mode, key, "result mismatch"))
            # Adaptive admission intentionally changes iteration counts and
            # can make a different path hot. The fixed arms must match exactly.
            if mode != "adaptive" and expected.setdefault(key, evidence) != evidence:
                raise ValueError((pair, mode, key, expected[key], evidence))
            writer.writerow([pair, order_id, mode, *row.values()])
        assert len(seen) == 23 * 7 and seen == checksums.keys()
        sys.stdout.flush()
    print(
        f"{pair}/{pairs} outputs match, fixed-policy code fingerprints match",
        file=sys.stderr,
    )
