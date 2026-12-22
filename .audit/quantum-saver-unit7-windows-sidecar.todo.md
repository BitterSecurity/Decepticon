# Unit 7 Windows saver sidecar correction

- [x] Reproduce it yourself on the matching surface via the driver skill.
  - Native Windows Rust 1.100.1 compiled the exact product and ran the 37 Quantum run tests.
  - Seventeen non-saver tests passed; all 20 saver-opening tests failed with
    `UnsafePath(...index.sqlite-wal)` before the official saver became usable.
  - The dedicated Windows regression at `0af949a4` failed 0/1 with the same `UnsafePath`.
- [x] Binary-search the cause.
  - WorkStore creates WAL and SHM after its initial sidecar protection pass.
  - Those files legitimately inherit the private parent DACL and are intentionally not marked
    `SE_DACL_PROTECTED`.
  - The official saver later calls `verify_private_path`, which requires the protected bit and
    therefore rejects the WorkStore's own safe inherited sidecars.
- [x] Plan the fix.
  - Shape A narrows each existing sidecar to the exact protected private DACL with `protect_path`
    under the held parent and init lock, then retains the returned handles.
  - Shape B adds a second semantic ACL verifier that accepts inherited ACE encodings.
  - Select Shape A. It reuses the existing owner, reparse, hard-link, ACL and handle checks, makes
    the path strictly safer before the saver reads it, and avoids a second ACL policy parser.
- [x] Verify on the same surface.
  - The exact Windows regression passed 1/1 after `e8ef6d64`.
  - Native Windows Quantum run tests passed 38/38, including all 20 prior saver failures.
  - Native `work_store_private_windows` passed 5/5; the exact hard-linked-sidecar test passed 1/1.
  - Linux Quantum run tests passed 37/37. Linux and native Windows all-target Clippy, rustfmt and
    diff checks passed. Independent security correctness and no-comments reviews passed exact
    code head `b41b1495`.
- [x] Stage the commits so the failing repro lands before the fix in git history.
  - `0af949a4` is the RED regression and design record; `e8ef6d64` is the GREEN production fix.
- [x] Run Opening a PR. skip: parent owns Entire, publication, independent review and PR lifecycle.
