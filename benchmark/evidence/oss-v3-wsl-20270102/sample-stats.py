"""Record Docker's displayed CPU/memory metrics without environment or secrets."""

import argparse
import json
import subprocess
import time
from pathlib import Path

p = argparse.ArgumentParser()
p.add_argument("prefix")
p.add_argument("output")
p.add_argument("--samples", type=int, default=5)
a = p.parse_args()
with Path(a.output).open("a") as f:
    for i in range(a.samples):
        ids = subprocess.check_output(
            ["docker", "ps", "--filter", "name=" + a.prefix, "--format", "{{.Names}}"], text=True
        ).splitlines()
        if not ids:
            raise SystemExit("No matching running containers")
        start = time.time()
        raw = subprocess.check_output(
            ["docker", "stats", "--no-stream", "--format", "{{json .}}", *ids], text=True
        )
        row = {
            "timestamp": start,
            "sample": i,
            "containers": [json.loads(x) for x in raw.splitlines()],
        }
        f.write(json.dumps(row) + "\n")
        f.flush()
        time.sleep(2)
