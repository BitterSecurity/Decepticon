# Work execution graph verification

The builder selects the admitted work backend and `RuntimeEventsOnly` by construction. Source review must confirm that the coordinator and every specialist use the same `WorkToolScope` and that an absent browser selection supplies no browser tools.

On 2026-12-16, `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check`, `cargo metadata --manifest-path runtime/quantum-agent/Cargo.toml --no-deps --format-version 1`, and `git diff --check` passed. `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` exited 75 before compilation. Windows C: had 1.4 GiB free against the shared 5 GiB floor; WSL had 747.8 GiB free against the 20 GiB floor.

Cargo compilation and native OpenShell execution remain pending. This change does not demonstrate a real model invocation or a completed desktop run.
