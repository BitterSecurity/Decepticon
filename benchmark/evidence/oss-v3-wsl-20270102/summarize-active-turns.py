import json
import statistics
import sys
from pathlib import Path

r = json.loads(Path(sys.argv[1]).read_text())
t = r["trials"]
good = [x for x in t if x["success"]]
assert len(t) == 10 and len(good) == 10, "Require all ten completed, correct turns"
s = {
    "version": r["version"],
    "completed_correct_turns": len(good),
    "failures": len(t) - len(good),
    "container": r["container"],
    "metrics": {},
}
for k in [
    "cpu_seconds",
    "mean_cpu_percent_one_core",
    "median_working_set_mib",
    "peak_sampled_working_set_mib",
    "elapsed_seconds",
]:
    a = [x[k] for x in good]
    s["metrics"][k] = {"median": statistics.median(a), "min": min(a), "max": max(a)}
s["served_models"] = sorted({x for q in good for x in q["served_models"]})
s["sample_count"] = sum(len(x["samples"]) for x in good)
print(json.dumps(s, indent=2))
