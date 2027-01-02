import json
import re
import statistics
import sys
from pathlib import Path

rows = [json.loads(x) for x in Path(sys.argv[1]).read_text().splitlines()]


def mem(s):
    match = re.match(r"([0-9.]+)\s*([A-Za-z]+)", s)
    if match is None:
        raise ValueError(f"Invalid Docker memory value: {s!r}")
    v, u = match.groups()
    return (
        float(v)
        * {
            "B": 1,
            "KiB": 1024,
            "MiB": 1024**2,
            "GiB": 1024**3,
            "kB": 1000,
            "MB": 1000**2,
            "GB": 1000**3,
        }[u]
        / 1024**2
    )


by = {}
for r in rows:
    totalcpu = totalmem = 0
    for c in r["containers"]:
        n = c["Name"]
        cpu = float(c["CPUPerc"].strip("%"))
        m = mem(c["MemUsage"])
        totalcpu += cpu
        totalmem += m
        by.setdefault(n, []).append((cpu, m))
    by.setdefault("TOTAL", []).append((totalcpu, totalmem))
result = {
    "samples": len(rows),
    "start_unix": rows[0]["timestamp"],
    "end_unix": rows[-1]["timestamp"],
    "containers": {},
}
for name, values in by.items():
    result["containers"][name] = {}
    for i, metric in [(0, "cpu_percent_one_core"), (1, "memory_mib")]:
        a = [v[i] for v in values]
        result["containers"][name][metric] = {
            "median": statistics.median(a),
            "min": min(a),
            "max": max(a),
        }
print(json.dumps(result, indent=2))
