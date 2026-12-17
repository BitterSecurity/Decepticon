# Work-owned Quantum intake integration

Base: latest remote `main` `414c4899316d889b2912ef5c7f314b80f137afa6`.

The old #1526 runner was adapted to the current v3 WorkStore, which already owns persisted composer drafts. Schema v4 retains v3 `work_drafts` and adds pinned tool-free intake conversations plus claimed turn states. The authenticated loopback protocol and the same-user Unix socket or Windows named pipe now share one `IntakeEngine`; the old draft connected only loopback HTTP, while the desktop uses local attach. A focused Linux socket test submits a work through that transport and waits for saved assistant text from a deterministic tool-free model. A v3 upgrade test retains an unsent draft and pending turn, then claims and completes the turn. The older first-message, draft, and local attach tests remain present.

| Local check | Result |
| --- | --- |
| `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` | Exit 0. |
| `cargo metadata --manifest-path runtime/quantum-agent/Cargo.toml --locked --offline --no-deps --format-version 1` | Exit 0. |
| `git diff --check HEAD` | Exit 0. |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime local_socket_provisions_and_persists_tool_free_reply --lib` | Exit 75 before compilation. C: 1.4 GiB free against 5 GiB shared floor; WSL 758.7 GiB free against 20 GiB floor. |

No Rust compile or model reply is claimed at this head. Exact-head Rust and native Windows checks remain required. Native settings and live assistant observation in the renderer are separate changes. This runner does not approve RoE, admit a sandbox, start execution, or expose a model key to the renderer.
