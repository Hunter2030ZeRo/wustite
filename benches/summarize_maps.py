"""Produce per-case medians and paired percent changes with bootstrap intervals."""

import csv
import math
import random
import statistics
import sys
from collections import defaultdict

data = defaultdict(lambda: defaultdict(lambda: defaultdict(list)))
with open(sys.argv[1], newline="") as source:
    for row in csv.DictReader(source):
        row["jit_ns"] = int(row["prepare_ns"]) + int(row["compile_ns"])
        data[row["case"]][int(row["pair"])][row["mode"]].append(row)
pairs = sorted(data["ema"])
assert len(data) == 23 and len(pairs) >= 2
rng = random.Random(20261221)
draws = [rng.choices(range(len(pairs)), k=len(pairs)) for _ in range(5000)]
writer = csv.writer(sys.stdout, lineterminator="\n")
writer.writerow(
    [
        "case",
        "metric",
        "baseline",
        "candidate",
        "baseline_value",
        "candidate_value",
        "change_pct",
        "ci_low_pct",
        "ci_high_pct",
    ]
)
median = statistics.median
suite = list(data)[:13]
assert suite[-1] == "strings/concat"


def summarize(case, metric, cases, baseline, candidate):
    # Aggregate within each process first. A whole process pair is the
    # resampling unit, so shared scheduling noise is not treated as independent.
    values = {baseline: [], candidate: []}
    for pair in pairs:
        for mode in values:
            per_case = []
            for name in cases:
                rows = data[name][pair][mode]
                assert len(rows) == 7
                per_case.append(median(int(r[metric]) for r in rows if r[metric] != ""))
            if metric == "bytes":
                agg = sum(per_case)
            elif len(cases) == 1:
                agg = per_case[0]
            else:
                agg = statistics.geometric_mean(per_case)
            values[mode].append(agg)
    control, treatment = values.values()
    result = [
        case,
        metric,
        baseline,
        candidate,
        round(median(control), 2),
        round(median(treatment), 2),
    ]
    if min(control + treatment) <= 0:
        writer.writerow(result + ["", "", ""])
        return
    delta = [(b / a - 1) * 100 for a, b in zip(control, treatment)]
    dist = sorted(median([delta[i] for i in draw]) for draw in draws)
    writer.writerow(
        result + [round(v, 3) for v in (median(delta), dist[125], dist[4874])]
    )


for base, trial in [
    ("direct", "eager"),
    ("direct", "selective"),
    ("selective", "adaptive"),
    ("direct", "adaptive"),
    ("eager", "adaptive"),
]:
    for metric in (
        "parse_ns",
        "frontend_ns",
        "first_ns",
        "total_ns",
        "jit_ns",
        "warm_ns",
        "bytes",
    ):
        active = suite[:-1] if metric == "jit_ns" else suite
        summarize(
            "native12" if metric == "jit_ns" else "suite13", metric, active, base, trial
        )
        for name in data:
            summarize(name, metric, [name], base, trial)
