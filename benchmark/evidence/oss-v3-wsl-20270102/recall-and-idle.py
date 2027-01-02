import json
import subprocess
import sys
import time
from pathlib import Path

v = sys.argv[1]
b = ["tmux", "-L", "ossqa"]
marker = "QA-PERSIST-" + v[-1]
prompt = "Without using any tools, what exact QA-PERSIST marker did I ask you to remember? Reply only with that marker."
subprocess.run(b + ["send-keys", "-t", v, "-l", prompt], check=True)
time.sleep(2)
submitted = time.time()
subprocess.run(b + ["send-keys", "-t", v, "Enter"], check=True)
for _ in range(120):
    s = subprocess.check_output(b + ["capture-pane", "-pt", v], text=True)
    if "● " + marker in s and "Working..." not in s and "Enter send" in s:
        break
    if "Pane is dead" in s:
        raise RuntimeError("TUI exited")
    time.sleep(1)
else:
    raise RuntimeError("No completed marker recall")
answered = time.time()
Path("work/evidence/" + v + "-retention-answer.txt").write_text(s)
print(v + " marker recall verified; settling 30 seconds", flush=True)
time.sleep(30)
record = {
    "version": v,
    "prompt": prompt,
    "expected": marker,
    "submitted_unix": submitted,
    "completed_answer_unix": answered,
    "settle_seconds": 30,
    "sampling_started_unix": time.time(),
    "samples": 15,
}
Path("work/evidence/" + v + "-resumed-idle-method.json").write_text(
    json.dumps(record, indent=2) + "\n"
)
subprocess.run(
    [
        sys.executable,
        "work/sample-stats.py",
        "",
        "work/evidence/" + v + "-resumed-idle-stats.jsonl",
        "--samples",
        "15",
    ],
    check=True,
)
with Path("work/evidence/" + v + "-resumed-idle-summary.json").open("w") as f:
    subprocess.run(
        [
            sys.executable,
            "work/summarize-stats.py",
            "work/evidence/" + v + "-resumed-idle-stats.jsonl",
        ],
        stdout=f,
        check=True,
    )
print(v + " resumed idle sampling complete", flush=True)
