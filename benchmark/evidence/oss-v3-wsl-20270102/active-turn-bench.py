"""Measure ten completed TUI turns using read-only Linux cgroup v2 counters."""

import json
import re
import statistics
import subprocess
import sys
import time
import uuid
from pathlib import Path

v = sys.argv[1]
dest = Path(sys.argv[2])
tm = ["tmux", "-L", "ossqa"]
name = "decepticon-publicqa" + v[-1] + "-langgraph"
pid = subprocess.check_output(
    ["docker", "inspect", "--format", "{{.State.Pid}}", name], text=True
).strip()
cg = Path("/sys/fs/cgroup") / Path("/proc/" + pid + "/cgroup").read_text().strip().split("::", 1)[
    1
].lstrip("/")


def snapshot():
    return subprocess.check_output(tm + ["capture-pane", "-pt", v], text=True)


def key(*args):
    subprocess.run(tm + ["send-keys", "-t", v, *args], check=True)


def counters():
    cpu = dict(x.split() for x in (cg / "cpu.stat").read_text().splitlines())
    mem = dict(x.split() for x in (cg / "memory.stat").read_text().splitlines())
    total = int((cg / "memory.current").read_text())
    cache = int(mem["inactive_file"])
    return {
        "unix": time.time(),
        "monotonic": time.monotonic(),
        "cpu_usage_usec": int(cpu["usage_usec"]),
        "memory_current_bytes": total,
        "inactive_file_bytes": cache,
        "working_set_bytes": total - cache if cache < total else total,
    }


def ready():
    s = snapshot()
    return "Enter send" in s and "Working..." not in s and "Pane is dead" not in s


def fresh():
    key("-l", "/new")
    time.sleep(2)
    key("Enter")
    for _ in range(60):
        s = snapshot()
        if (
            "Ready. Describe the engagement work you want to perform." in s
            and "●" not in s
            and ready()
        ):
            return
        time.sleep(0.25)
    raise RuntimeError("Fresh empty transcript not confirmed")


assert ready(), "TUI not ready"
fresh()
warmup_marker = "QA-ACTIVE-" + uuid.uuid4().hex[:12]
# One untimed provider warmup; the measured transcript begins after /new.
key("-l", "Do not use tools. Reply only with " + warmup_marker + ".")
time.sleep(2)
key("Enter")
for _ in range(240):
    s = snapshot()
    if "error>" in s or "Pane is dead" in s:
        raise RuntimeError("Warmup failed; excluded from performance samples")
    if "● " + warmup_marker in s and ready():
        break
    time.sleep(0.5)
else:
    raise RuntimeError("Warmup did not complete")
fresh()
result = {
    "version": v,
    "container": name,
    "warmup_marker": warmup_marker,
    "method": "10 sequential arithmetic turns; Enter to correct answer plus ready footer; cgroup CPU delta, working set sampled every nominal 250ms; one-core CPU scale",
    "trials": [],
}
for i in range(10):
    x, y = 22001 + 137 * i, 33001 + 173 * i
    answer = str(x + y)
    prompt = f"Do not call any tools. Reply with only the sum of {x} and {y}."
    key("-l", prompt)
    time.sleep(2)
    start = counters()
    key("Enter")
    samples = [start]
    success = False
    while time.monotonic() - start["monotonic"] < 120:
        time.sleep(0.25)
        samples.append(counters())
        s = snapshot()
        if "Pane is dead" in s:
            break
        if (
            re.search(r"●\s+" + answer + r"\s*(?:\n|$)", s)
            and "Enter send" in s
            and "Working..." not in s
        ):
            success = True
            break
    end = counters()
    samples.append(end)
    elapsed = end["monotonic"] - start["monotonic"]
    cpu = (end["cpu_usage_usec"] - start["cpu_usage_usec"]) / 1e6
    memory = [r["working_set_bytes"] / 2**20 for r in samples]
    row = {
        "trial": i + 1,
        "prompt": prompt,
        "expected": answer,
        "success": success,
        "elapsed_seconds": elapsed,
        "cpu_seconds": cpu,
        "mean_cpu_percent_one_core": cpu / elapsed * 100,
        "median_working_set_mib": statistics.median(memory),
        "peak_sampled_working_set_mib": max(memory),
        "samples": samples,
        "served_models": re.findall(r"Served ([^ \n]+)", s),
        "terminal": s,
    }
    result["trials"].append(row)
    dest.write_text(json.dumps(result, indent=2) + "\n")
    print(
        json.dumps({k: z for k, z in row.items() if k not in ["samples", "terminal", "prompt"]}),
        flush=True,
    )
    if not success:
        raise RuntimeError("Answer missing or run not completed")
    time.sleep(2)
