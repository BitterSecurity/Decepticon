# Desktop intake reply observation, 2026-12-17

Base: #1529 head `b8b0365a`. This branch is a desktop UI and Tauri host slice. The real model runner is draft #1526; the authenticated readiness route is a separate draft dependency.

## Checked

- Writer installed the desktop package from its existing package store with `npm ci --ignore-scripts --prefer-offline` and ran the desktop TypeScript typecheck after the polling and race fixes: exit 0.
- `cargo fmt --all -- --check` in `clients/desktop/src-tauri` and `git diff --check b8b0365a...HEAD`: exit 0 on the task branch.
- Independent review found and prompted fixes for first-reply suppression, queued-turn visibility, a late history response overwriting a newer turn, and polling after an earlier blocked or uncertain turn. The final review result is recorded on the PR.
- Focused Cargo check through the shared build slot exited 75 before compiling. At that check, Windows C: had 2.9 GiB free, below the 5 GiB coordinator floor.

## Still to verify

- Run the current desktop and service heads together with a configured model and observe the same saved turn change from pending to completed, including the first reply and two queued turns.
- Run a native Tauri package and verify model-unconfigured, transient service error, work switch, restart recovery, and RoE card coexistence. This machine currently cannot start the Cargo/package gate through the shared slot.
- Browser preview deliberately has no model response and cannot establish this native flow. The readiness API dependency and #1526 must be integrated before this PR is considered merge-ready.
