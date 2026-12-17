# Desktop lake shell verification, 2026-12-17

This is a rendered UI check for the Tauri desktop renderer stacked on PR #1596 (`0d470247`). It does not establish native packaging or live agent intake.

## Source and screen choices

The screen keeps Manul's compact title strip, engagement rail, central conversation, docked composer, and optional details panel. It applies the SaaS `AppShellRail` navigation hierarchy and the local daybreak and midnight lake photographs from SaaS `origin/main` (`36726ffcc`). The photo bytes match those Git objects by SHA-256. [Desktop asset attribution](../../clients/desktop/src/assets/backgrounds/ATTRIBUTION.md) preserves the source licenses. The local renderer owns appearance and navigation state; Rust remains the owner of works and messages.

## Rendered checks

Ego Lite opened the Vite preview at a 1120 × 780 desktop viewport. The browser preview stores works in that tab, so these checks exercise the rendered interaction only. The new engagement was created by sending an authorized staging assessment. The work list, first message, and `Scope pending` state appeared. Reloading the page restored the work. A draft for that engagement remained separate from the unsent new-engagement draft when switching between them. Opening details displayed the same work, and Escape closed the panel and returned focus to its trigger. The composer grew from 72 to 180 px for 14 lines, capped its content at 180 px, and returned to 72 px for a short message. Its dock followed from 137 to 245 px and back; the textarea had no manual resize handle. With a long draft, opening details narrowed the composer from 748 to 541 px and grew it from 83 to 102 px; closing details restored both values. The final browser run emitted no `ResizeObserver` loop warning.

- [Night engagement](screenshots/desktop-saas-lake-engagement-night-20261217.png)
- [Night details](screenshots/desktop-saas-lake-details-night-20261217.png)
- [Day engagement](screenshots/desktop-saas-lake-engagement-day-20261217.png)
- [Composer after shortening](screenshots/desktop-saas-lake-composer-20261217.png)

`npm run typecheck --workspace @decepticon/desktop` and `git diff --check` passed. `bash ~/.local/bin/with-build-slot npm run build --workspace @decepticon/desktop` returned 75 before building: C: had 2.1 GiB free and the coordinator requires 5 GiB. The native Tauri package, service-backed persistence, and instrument views remain unverified. The PR stays a draft until the required build and native desktop flow run.
