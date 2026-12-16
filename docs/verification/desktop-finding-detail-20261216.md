# Saved Finding detail verification

- `npm ci --ignore-scripts --prefer-offline`: passed with the repository lockfile; 229 packages installed and no npm audit vulnerability reported.
- `npm run typecheck -w @decepticon/desktop`: passed.
- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all --check` and `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`: exit 75 before compilation. The shared build slot measured Windows C: at 0.6 GiB free against its 5 GiB floor, and WSL at 747.9 GiB against its 20 GiB floor. The slot was not bypassed.

Rust tests include exact-work/event lookup, legacy summary-only behavior and stored hash tampering, but could not execute. Native Windows packaging and a real OpenShell run are unverified.

Windows Ego Lite rendered the development preview at one desktop viewport. A preview work showed a Finding card; **Open saved finding** displayed its synthetic revision, and close/reopen kept the detail without a loading indicator. The first browser pass exposed a persistent loading label and a narrow side-by-side body caused by a shared card `div` rule. Both were corrected. The final detail body occupied the card width beneath its metadata. Screenshot: `C:\Users\catow\Pictures\Screenshots\decepticon-finding-detail-preview-20261216.png`. This verifies the visual interaction with labeled synthetic data, not native Tauri IPC or protected WorkStore reads.
