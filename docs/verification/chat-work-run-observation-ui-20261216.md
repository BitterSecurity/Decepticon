# Local run observation verification

This branch stacks the work event bridge above `origin/main` `2436796b`.

The source test asserts the latest run snapshot is scoped to its work and remains readable after the claim enters `needs_attention`. The existing event test covers cursor order and cross-work isolation. The native command accepts a work ID and cursor only; the server resolves the intent and generation.

- `npm ci --prefer-offline --no-audit --no-fund`: passed using the existing `package-lock.json`.
- `npm run typecheck --workspace @decepticon/desktop`: passed in the implementation worktree.
- After the request-order fix, `npm run typecheck --workspace @decepticon/desktop` passed using a temporary symlink to the already installed dependency tree. The symlink was removed after the check.
- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all --check` and `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime work_store::run_event::tests`: exited 75 before compilation. Windows C: had 1.9 GiB free; the shared slot requires 5 GiB.

The Rust test source, native Tauri package, and a real Quantum run remain unverified. The browser preview has no real run records to render, so it does not prove the native observation flow.

Ego Lite opened the desktop Vite preview, created a clearly labelled browser-only work, and reopened it after a page reload. The chat remained visible, the Run area said `Not started`, and no finding or evidence appeared. The captured desktop view is `C:\Users\catow\Pictures\Screenshots\decepticon-run-observation-empty-desktop-20261216.png`. The preview does not exercise the Tauri command or stored run events.

Independent source review found that overlapping poll and page requests could regress `needs_attention` to `claimed`. The UI now admits one in-flight run read per selected work. A new selection invalidates the prior read. A rendered empty-state check cannot prove the race is gone; a native run with changing state remains required.

Independent source review and no-comments review passed after the request-order fix. The combined branch passed desktop typecheck, Rust format check, and diff check after integration.
