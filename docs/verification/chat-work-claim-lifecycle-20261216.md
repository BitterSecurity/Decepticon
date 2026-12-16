# Desktop work claim lifecycle verification

Source scope: WorkStore schema v8 and atomic run intent claim/current-read/interruption methods. There is no stdio, Tauri, agent, sandbox or tool caller. The native app still cannot start a run.

`cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all` and `git diff --check` passed. The affected test command was `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime work_store::run_intent::tests --lib`. The shared build slot returned exit 75 before compilation on 2026-12-16 because Windows C: had 3.6 GiB free, below its 5 GiB requirement; WSL had 750.2 GiB free. Thus the new tests and migration have not been compiled or executed. Native packaging, real OpenShell behavior and restart integration remain unverified.

The added source tests cover v7-to-v8 schema migration, one winner among concurrent claims, rejected repeat claim, generation-bound current read, expired windows, a newer chat turn, interruption to `needs_attention` and refusal of a second intent. Both private work-server startup modes call `mark_interrupted_claims` after acquiring the sole service lease and before serving requests. A native restart check remains unrun.
