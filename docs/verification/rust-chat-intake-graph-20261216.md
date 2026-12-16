# Decepticon intake graph local verification

The `decepticon_intake` Quantum graph uses the Decepticon model assignment with its own prompt and `intake` purpose. It calls Quantum Harness directly with no tools, middleware or structured output strategy. The existing `decepticon` execution and Soundwave graphs retain their builders.

On 2026-12-16, the source candidate at `d7bfe8c4` ran these checks in `/home/catow/GIT/decepticon-chat-intake-graph`. The Rust files in this split branch were copied byte-for-byte from that candidate; exact-head checks for this branch are recorded below when available.

| Check | Observed result |
| --- | --- |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --lib intake` | 2 passed. The compiled graph had no `tools` node, and the mock model received no tool definitions. The purpose handler returned `intake` for `decepticon_intake` and kept Soundwave as `planning`. |
| `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin server` | Exit 0. The server binary compiled with intake graph registration. |
| `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --bin server -- -D warnings` | Exit 0. |
| `bash scripts/dev-rust.sh --focused fmt --all -- --check` and `git diff --check` | Exit 0. |

The split core worktree initially received coordinator exit 75 before compilation when Windows C: had 4.6 GiB free against the 5 GiB minimum; WSL had 754.8 GiB free. After measured C: recovery, the exact source head `3f539514` passed `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --lib intake` (2/2), `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin server` (exit 0), and `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --bin server -- -D warnings` (exit 0). `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` and `git diff --check` also passed. The four affected Rust source files remain byte-identical to the previously tested `d7bfe8c4` candidate.

The checks prove the compiled graph's tool boundary against a mock model. They do not prove a real model answer, WorkStore persistence, server-side thread purpose pinning, proposal approval, OpenShell isolation, CLI integration or desktop behavior. A later service unit must bind the intake thread to one work and persist a structured proposal through a trusted operator path.
