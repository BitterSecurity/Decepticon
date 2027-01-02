# Public-release WSL measurement evidence

These files accompany [the comparison](../../oss-v3-resource-comparison.md).
They record public releases on one WSL host on 2027-01-02 UTC. No source image
was built. JSONL timestamps are Unix seconds. Credentials and installation
configuration are excluded.

`*-images.json` records each available image's release digest and Docker's
containerd `.Size`. The latter is not the Cloud uncompressed-image metric.
`*-stats.jsonl` contains raw Docker-displayed CPU/memory samples;
`*-summary.json` contains per-container and simultaneous-stack median/min/max.
The samples within one session are not independent benchmark repetitions.
`*-tui-latency.json` records prompt, expected answer, success and elapsed time.
The timer stops at the first terminal snapshot containing the correct answer,
not necessarily run closure. `*-restart.json` is one restart observation.

Recompute a saved summary with:

```sh
python3 summarize-stats.py v3-active-stats.jsonl
```

To collect a new run on an already-running isolated QA stack, with no unrelated containers running:

```sh
python3 sample-stats.py '' run.jsonl --samples 30
python3 tui-bench.py v3 answers.json
```

The original v3 collection used an empty container prefix to include its dynamic
OpenShell sandbox and supervisor. No unrelated containers were running then.
The TUI script expects a ready pane in the `tmux -L ossqa` server and sends
five arithmetic-only prompts. It does not install, authenticate or run recon.
Use the documented same model, profile and terminal size before comparing runs.
Disk snapshots include shared/pre-existing content and cannot establish a
per-version physical installation delta.

Active-question follow-up: `v2-active-turns.json` and `v3-active-turns.json` contain raw counters and terminal snapshots for ten completed questions each. `active-turn-verification.json` records verified answers, model route and zero model-selected tool calls. State extracts retain only message types, content and tool calls. `summarize-active-turns.py` recomputes per-turn aggregate statistics. Run `python3 verify-active-evidence.py` to verify the adjacent saved counters, summaries and message extracts without a running stack.

`active-turn-bench.original.txt` preserves the exact collector source used for
the measurements; verify it with `sha256sum -c active-turn-bench.sha256` from
this directory. The executable Python helpers were subsequently formatted to
repository standards. The active collector retains the same parsed code apart
from import ordering and grouping. The Docker-stat parser now reports invalid
memory input explicitly, and the older TUI helper initializes its snapshot
variable before polling. Offline replay reproduces the recorded results.
