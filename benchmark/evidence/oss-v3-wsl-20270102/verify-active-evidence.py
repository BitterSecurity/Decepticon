import json
import math
import re
import statistics
from pathlib import Path

p = Path(__file__).resolve().parent
report = {
    "versions": {},
    "scope": "Ten arithmetic turns per version; one sequential session each; agent container only",
}
for v in ["v2", "v3"]:
    r = json.loads((p / (v + "-active-turns.json")).read_text())
    s = json.loads((p / (v + "-active-turn-summary.json")).read_text())
    trials = r["trials"]
    assert len(trials) == 10
    for i, t in enumerate(trials):
        assert t["success"] and t["expected"] == str(22001 + 137 * i + 33001 + 173 * i)
        assert re.search(r"●\s+" + t["expected"] + r"\s*(?:\n|$)", t["terminal"])
        assert "Enter send" in t["terminal"] and "Working..." not in t["terminal"]
        assert t["served_models"] == ["auth/gpt-6-astra"]
        samples = t["samples"]
        cpu = (samples[-1]["cpu_usage_usec"] - samples[0]["cpu_usage_usec"]) / 1e6
        assert math.isclose(t["cpu_seconds"], cpu)
        assert math.isclose(
            t["peak_sampled_working_set_mib"], max(x["working_set_bytes"] for x in samples) / 2**20
        )
    for k, m in s["metrics"].items():
        xs = [t[k] for t in trials]
        assert m == {"median": statistics.median(xs), "min": min(xs), "max": max(xs)}
    state = json.loads((p / (v + "-active-turn-state.json")).read_text())
    messages = state["values"]["messages"]
    assert len(messages) == 20
    for i, t in enumerate(trials):
        h, a = messages[2 * i : 2 * i + 2]
        assert h["content"] == t["prompt"] and a["content"].strip() == t["expected"]
        assert not a.get("tool_calls")
    report["versions"][v] = {
        "correct_completed_turns": 10,
        "persisted_messages": 20,
        "model_tool_calls": 0,
        "served_model": s["served_models"],
        "sample_count": s["sample_count"],
    }
report["passed"] = True
(p / "active-turn-verification.json").write_text(json.dumps(report, indent=2) + "\n")
print(json.dumps(report, indent=2))
