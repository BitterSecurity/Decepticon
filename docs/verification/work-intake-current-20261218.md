# Work-owned Quantum intake integration

Base at task start: remote `main` `414c4899316d889b2912ef5c7f314b80f137afa6`. Rebased onto merged shared route #1643 at `9add5c0d5fd55fae3ef5dfe0b113caf0bcffac83`.

The old #1526 runner was adapted to the current v3 WorkStore, which already owns persisted composer drafts. Schema v4 retains v3 `work_drafts` and adds pinned tool-free intake conversations plus claimed turn states. The authenticated loopback protocol and the same-user Unix socket or Windows named pipe now share one `IntakeEngine`; the old draft connected only loopback HTTP, while the desktop uses local attach. A focused Linux socket test submits a work through that transport and waits for saved assistant text from a deterministic tool-free model. A v3 upgrade test retains an unsent draft and pending turn, then claims and completes the turn. The older first-message, draft, and local attach tests remain present.

The first hosted Rust and Windows named-pipe runs on `c41e362b` both reproduced `InvalidStoredState("unexpected intake_turns columns")` when reopening v4. `verify_v4` inherited the v2 intake-column assertion through `verify_drafts_v3`; it now checks v1 base tables and v3 drafts separately before verifying the v4 intake schema. After #1643 merged, Work Intake startup changed to its shared async route resolver, so forced LiteLLM aliases require authenticated inventory and remote HTTP is rejected before key access. The API and Work process now make the same route decision.

The next hosted Rust run on `9aed6493` passed 473 runtime tests but failed two upgrade fixtures. The v2 fixture had only changed `user_version` on a v4 schema, so v2 validation correctly rejected its v4 intake columns. It now reconstructs the actual v2 intake table and removes the v4 conversation table. The v3 fixture made several schema edits through a connection pool and hit a stale table-name conflict; both fixtures now use one SQLite connection for their ordered schema downgrade. Their upgraded data assertions are unchanged. The exact new head must rerun the full gate.

| Local check | Result |
| --- | --- |
| `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` | Exit 0. |
| `cargo metadata --manifest-path runtime/quantum-agent/Cargo.toml --locked --offline --no-deps --format-version 1` | Exit 0. |
| `git diff --check HEAD` | Exit 0. |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime local_socket_provisions_and_persists_tool_free_reply --lib` | Exit 75 before compilation. C: 1.4 GiB free against 5 GiB shared floor; WSL 758.7 GiB free against 20 GiB floor. |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime work_intake::tests --lib` after route integration | Exit 75 before compilation. C: 1.4 GiB free; WSL 758.8 GiB free. |

No Rust compile or model reply is claimed locally at the updated head. Exact-head Rust and native Windows checks plus an installed native app reply remain required. Native settings and live assistant observation in the renderer are separate changes. This runner does not approve RoE, admit a sandbox, start execution, or expose a model key to the renderer.
