---
name: verify
description: Prove a Decepticon change on the real desktop, Quantum, or pull-request path. Use after a product or review change, before calling the work done.
---

Follow the installed pstack skills. Prove It Works is the bar. Use
create-verification-skill when a surface still has no drive recipe. Use
interrogate when a change or design needs an adversarial run. A passing unit
test or your own review is not the proof.

Run from the task worktree. After the change, build and start the real path,
try to break it, then record each command and what it printed. Do not pull or
run a local model.

## Desktop distribution

Run the public boundary check with `python3 tests/ci/test_desktop_boundary.py`.
The private desktop repository owns renderer, native and installer verification.
Public boundary checks do not establish native readiness.

## Quantum

```bash
scripts/dev-rust.sh +1.100 build --locked --bin work_server --bin server
```

```bash
export WORK_SERVER="$(scripts/dev-rust.sh --print-target-dir)/debug/work_server"
export WORK_HOME="$(mktemp -d)"
python3 -c 'import os,subprocess; s=os.urandom(32); print(s.hex()); b=os.environ["WORK_SERVER"]; h=os.path.abspath(os.environ["WORK_HOME"]); p=subprocess.Popen([b,"--home",h,"--port","0"],stdin=subprocess.PIPE,stdout=subprocess.PIPE); p.stdin.write(s); p.stdin.close(); print(p.stdout.readline().decode(), end="")'
```

Ready when that prints the hex secret, then one JSON line with `port`. Drive
`POST /v1/works` with header `x-decepticon-work-auth` set to that hex. Usage
is in `runtime/quantum-agent/src/bin/work_server.rs`. The private contract is
in `docs/design/chat-work-local-service.md`.

Start Quantum `server` only when `DECEPTICON_QUANTUM_MODEL_BASE_URL` and
`DECEPTICON_QUANTUM_MODEL_KEY_FILE` already exist:

```bash
"$(scripts/dev-rust.sh --print-target-dir)/debug/server" --host 127.0.0.1 --port 2025
curl -sS http://127.0.0.1:2025/dc/v1
curl -sS -X POST http://127.0.0.1:2025/dc/v1/engagements -H 'content-type: application/json' -d '{"engagement":"local-review","workspace":"/private/workspace","role":"decepticon"}'
```

If the model route is missing, record the startup refusal. Do not invent a
route. On the live listener, try a missing field, the same request twice, a
canceled or interrupted run, and an empty or stale stream. Request shapes are
in `runtime/quantum-agent/tests/dc_v1.rs`.

## Pull request

Read the review with `gh pr view` and `gh api`. Rerun the behavior it asked
for with the matching desktop, `work_server`, or `/dc/v1` command above.
Record that command and its output. A reply that only restates the diff is
not the proof.
