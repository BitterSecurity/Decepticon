# Rust OpsControl migration check

The source base was `origin/main` at `a46130eb25dcc9a5eb3c98e928e59d95014a959d`.
The Python reference is `tools/ops/client.py`, `tools/ops/tools.py`, and
`middleware/opscontrol_notifications.py`. The Rust port uses the existing
`reqwest` Unix socket transport. It adds four coordinator tools and the
`opscontrol-notification` middleware in the role's recorded slot order.

## Local results

The focused `opscontrol::tests` suite passed 2/2. Its test daemon accepted
real HTTP requests on a temporary Unix socket. It checked the start route,
encoded engagement query, `starting` to `running` to `stopped` reminders,
deduplication, and isolation from another engagement's workload. The
existing `agent::tests` suite passed 16/16 after the graph builder change.
`cargo +1.100 check --locked --lib --bins` and Clippy for library, binaries,
and tests with `-D warnings` passed. Cargo commands used the shared build
coordinator with the existing target directory. `cargo fmt --check` and
`git diff --check` passed.

## Cutover gate

The default Compose service still starts Python LangGraph. It does not mount
the OpsControl socket into the experimental Rust image. An actual launcher
daemon, Rust server, model call, and CLI/TUI run have not yet been measured
together. This port is not evidence of full Python-to-Rust parity or a v3.0.0
release. The full production Docker build was not run because the shared
build coordinator required at least 25 GiB free on C: and the machine had
about 20 GiB free at this check.
