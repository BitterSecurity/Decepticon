import json
import re
import subprocess
import sys
import time
from pathlib import Path

pane = sys.argv[1]
dest = Path(sys.argv[2])
b = ["tmux", "-L", "ossqa"]
rows = []


def shot():
    return subprocess.check_output(b + ["capture-pane", "-pt", pane], text=True)


initial = shot()
if "Pane is dead" in initial or "Conversation" not in initial or "Enter send" not in initial:
    raise SystemExit("TUI pane is not ready")
for i in range(5):
    x, y = 12001 + i * 137, 23001 + i * 173
    answer = str(x + y)
    prompt = f"Do not call any tools. Reply with only the sum of {x} and {y}."
    subprocess.run(b + ["send-keys", "-t", pane, "-l", prompt], check=True)
    time.sleep(2)
    before = time.time()
    start = time.monotonic()
    subprocess.run(b + ["send-keys", "-t", pane, "Enter"], check=True)
    success = False
    s = ""
    for _ in range(240):
        s = shot()
        if "Pane is dead" in s:
            raise SystemExit("TUI exited before an answer")
        if re.search(r"●\s+" + answer + r"\s*(?:\n|$)", s):
            success = True
            break
        time.sleep(0.5)
    elapsed = time.monotonic() - start
    row = {
        "trial": i + 1,
        "submitted_unix": before,
        "prompt": prompt,
        "expected": answer,
        "success": success,
        "elapsed_seconds": elapsed,
        "terminal": s,
    }
    rows.append(row)
    dest.write_text(json.dumps(rows, indent=2))
    print(json.dumps({k: v for k, v in row.items() if k != "terminal"}), flush=True)
    if not success:
        break
    time.sleep(2)
