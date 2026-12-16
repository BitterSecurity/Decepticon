# Desktop scope approval verification

Source branch: `feat/chat-work-approval-ui-impl`. Approval remains inside the protected WorkStore. The new native command forwards the displayed candidate ID and SHA-256; the browser preview rejects approval.

`npm run typecheck -w clients/desktop` passed with the existing package store. `cargo +1.100 fmt --all -- --check` passed in both affected Rust crates, and `git diff --check` passed. The affected WorkStore test now checks the protected approval read before and after approval; the stdio test checks a missing approval and rejects a missing candidate.

Pending checks: run those affected Rust unit and stdio tests, render the desktop confirmation, and verify native Tauri approval and restart. C: had 3.82 GiB free at implementation start, below the shared build slot's 5 GiB admission floor, so heavy Cargo verification was not attempted. No native execution or isolation claim follows from this source change.
