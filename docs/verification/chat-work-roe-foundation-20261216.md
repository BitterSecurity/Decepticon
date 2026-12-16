# Local verification — RoE proposal foundation

- `go test ./internal/engagement ./cmd -run 'TestRejectManagedWork|TestWriteDraftScope' -count=1` in `clients/launcher`: passed.
- `cargo +1.100 fmt --all -- --check` and `git diff --check`: passed after formatting.
- Rust candidate/approval, strict-preflight and publication tests were added but not run. C: free space is below the shared build slot's 5 GiB floor. No Cargo compile, Windows native package or installed-app QA was performed.
- Typed candidate proposal and latest-candidate reads are connected through stdio and Tauri to an in-chat RoE review card. The card displays exact JSON and SHA-256; changing a field hides the old digest. Browser demo mode omits the native-only card. Rendered desktop QA and TypeScript typecheck remain unrun because workspace dependencies are absent and the C: disk is below the shared heavy-build floor.
- There is no stdio/Tauri approval command. The internal approval implementation is not reachable from the app. Cross-platform publication remains source-only and requires native Linux and Windows tests before exposure. A separate tool-free structured model extraction turn is still required to auto-prepare typed fields from the chat; the present model only asks questions and summarizes in prose.
- Approval receipts need live revalidation on status read and execution admission. A stored `approved` flag alone is not authority. No execution admission path is exposed by this unit.
