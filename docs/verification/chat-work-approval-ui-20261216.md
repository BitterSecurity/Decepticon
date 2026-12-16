# Desktop scope approval verification

Source branch: `feat/chat-work-approval-ui-impl`. Approval remains inside the protected WorkStore. The new native command forwards the displayed candidate ID and SHA-256; the browser preview rejects approval.

`npm run typecheck -w clients/desktop` passed with the existing package store. `cargo +1.100 fmt --all -- --check` passed in both affected Rust crates, and `git diff --check` passed. The affected WorkStore test now checks the protected approval read before and after approval; the stdio test checks a missing approval and rejects a missing candidate.

Pending checks: run those affected Rust unit and stdio tests, render the desktop confirmation, and verify native Tauri approval and restart. C: had 3.82 GiB free at implementation start, below the shared build slot's 5 GiB admission floor, so heavy Cargo verification was not attempted. No native execution or isolation claim follows from this source change.

Independent review found that a raw approval row could falsely display an approved scope after publication drift, that an unknown status permitted retry, and that the overview/composer contradicted the protected store after approval. The follow-up checks candidate and approved bytes, latest completed turn, published file and policy before returning an approved status; any mismatch is displayed as needs-attention. Unknown status now disables approval and intake. The overview follows the protected status, and approved/pending works show why scope intake is locked. A focused store assertion alters the published RoE bytes and expects needs-attention on status read. These new Rust assertions remain unrun until the shared build gate admits Cargo.
