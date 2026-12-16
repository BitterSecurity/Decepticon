# Saved Finding detail verification

- `npm ci --ignore-scripts --prefer-offline`: passed with the repository lockfile; 229 packages installed and no npm audit vulnerability reported.
- `npm run typecheck -w @decepticon/desktop`: passed.
- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all --check` and `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`: exit 75 before compilation. The shared build slot measured Windows C: at 0.6 GiB free against its 5 GiB floor, and WSL at 747.9 GiB against its 20 GiB floor. The slot was not bypassed.

Rust tests include exact-work/event lookup, legacy summary-only behavior and stored hash tampering, but could not execute. Native Windows packaging and a real OpenShell run are unverified. A desktop browser preview of the interaction is still required before review readiness.
