# Combined desktop source preview, 2026-12-16

This local integration branch combines the exact RoE approval UI (`86502245`), one-work OpenShell provisioning prerequisite (`a336984d`), and Manul-derived glass composer (`bee2194e`) on fetched OSS `main` `2436796b`. It is a verification staging branch; the sandbox method has no run or tool caller.

- `npm run typecheck -w clients/desktop`: passed after both UI branches were merged, using the existing package download store.
- `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` and the corresponding `clients/desktop/src-tauri/Cargo.toml` check: passed after the merge. `git diff --cached --check`: passed.
- Ego Lite desktop Chromium at 1440×900: a synthetic first chat message created a browser-only work; opening scope review kept chat and composer visible, focused **Close scope review**, and mounted one optical composer underlay. The browser preview showed zero approval/confirmation buttons and made no native approval call. Screenshot: `C:\Users\catow\Pictures\Screenshots\decepticon-integrated-chat-review-glass-1440-20261216.png`. The TaskSpace and Vite server were closed after the check.

This does not verify native Tauri IPC, approved-file publication, OpenShell isolation, actual model intake, a run, findings, or optional instruments. The Rust tests, real OpenShell gateway tests and Windows native package are pending because C: had about 3.8 GiB free, below the shared build slot's 5 GiB floor. No CI or native pass is inferred from the browser preview.
