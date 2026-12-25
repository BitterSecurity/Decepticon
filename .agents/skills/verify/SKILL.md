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
run a local model. Do not copy reference-app guidance cards or conversation
cards.

## Desktop

```bash
npm ci --ignore-scripts --no-audit --no-fund
npm run build -w clients/desktop
npm run dev -w clients/desktop
```

Ready when Vite serves `http://127.0.0.1:1422/`. Drive the page. Check layout,
app shell, the `Message Decepticon` composer, and atmosphere (`day`, `dusk`,
`night`). Try empty send, a long message, and a non-default window size.
Browser preview is tab-local. It is not the native host.

Build `work_server`, then launch Tauri:

```bash
scripts/dev-rust.sh +1.100 build --locked --bin work_server
export DECEPTICON_DESKTOP_WORK_SERVER="$(scripts/dev-rust.sh --print-target-dir)/debug/work_server"
npm run tauri -w clients/desktop -- dev
```

On Windows use `scripts/desktop/package-windows.ps1`. On macOS use
`scripts/desktop/package-macos.sh`. Ubuntu Tauri needs WebKitGTK. If the
window stays blank, relaunch with `WEBKIT_DISABLE_COMPOSITING_MODE=1` and
`LIBGL_ALWAYS_SOFTWARE=1`. If the native window cannot start, record that
limit. Do not treat the browser preview as the native proof.

## Quantum

```bash
scripts/dev-rust.sh +1.100 build --locked --bin work_server --bin server
```

Start `work_server` with an absolute `--home`, `--port 0`, and exactly 32 secret
bytes on stdin. Ready when stdout prints one JSON line with `port`. Drive
`POST /v1/works` with header `x-decepticon-work-auth`. Usage is in
`runtime/quantum-agent/src/bin/work_server.rs`. The private contract is in
`docs/design/chat-work-local-service.md`.

`/dc/v1` is on the Quantum `server` binary:

```bash
"$(scripts/dev-rust.sh --print-target-dir)/debug/server" --host 127.0.0.1 --port 2025
curl -sS http://127.0.0.1:2025/dc/v1
```

Start `server` only when `DECEPTICON_QUANTUM_MODEL_BASE_URL` and
`DECEPTICON_QUANTUM_MODEL_KEY_FILE` already exist. If they do not, record the
startup refusal. Do not invent a model route. Then still hit the same `/dc/v1`
routes on the loopback listener from:

```bash
scripts/dev-rust.sh --focused +1.100 test --locked --test dc_v1 -- --nocapture
```

That test is not a substitute for a running operator `server`. On whichever
listener is up, try a missing field, the same request twice, a canceled or
interrupted run, and an empty or stale stream. Request shapes are in
`runtime/quantum-agent/tests/dc_v1.rs`.

## Pull request

Read the review. Rerun the behavior it asked for. Record the command and the
output. Use `gh pr view` and `gh api` for the review text. A reply that only
restates the diff is not the proof.
