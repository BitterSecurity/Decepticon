# RoE work service API verification · 2026-12-17

Base: #1527 head `5e849a8536b3f5af52e0c4ec501acbd61b087516` on #1526. This change adds only authenticated local work service routes. The native host confirmation and execution admission are separate work.

## Evidence

- `cargo fmt --all -- --check`: passed at `f6143e42`.
- `git diff --check 5e849a85...HEAD`: passed at `f6143e42`; task worktree clean.
- At `f6143e42`, `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime` exited 75 before Cargo. Windows C: had 3.9 GiB free against the coordinator's 5 GiB floor; WSL had 752.6 GiB free. The affected Rust code and HTTP tests had not compiled locally at that point.
- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime ...`: shared build slot likewise exited 75 before test execution.
- Independent code review at `9359ad65` identified a state-changing GET. Commit `f6143e42` made receipt lookup read-only. Independent re-review at `f6143e42` passed with no further code findings. The pending-receipt store test now asserts that GET-style lookup leaves work in `approval_pending` without publishing `plan/roe.json`.
- When C: recovered above the slot floor, compiling the affected tests exposed those pending-receipt assertions in the wrong test: `roe` was undefined there and the work was already approved. The assertions were moved to `pending_receipt_recovers_missing_projection_after_reopen`, where `roe` exists and the receipt is pending. `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime roe::tests -- --nocapture` passed 9 tests, including FIFO rejection and receipt recovery. `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_service_local` passed 5 HTTP/service tests. `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`, Cargo format, and `git diff --check` passed locally.

## Remaining validation

Confirm the native Tauri host keeps the service token out of React and requires an operator confirmation showing the exact candidate digest before it calls POST approval. The cross-branch #1529 card and this service have not been packaged or exercised together, so this PR remains draft and does not admit a sandbox or execution.
