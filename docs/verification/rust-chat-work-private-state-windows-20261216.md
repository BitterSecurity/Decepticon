# Native Windows private work state, local verification

This unit prepares the native Windows host store. `WorkStore::open` opens each
existing home-path component without following a reparse point and without
sharing delete access. It creates the home, `state` and `state/engagements`
directories with a protected DACL for the current user and SYSTEM, verifies
their owner and DACL from open handles, and holds those directory handles for
the store's lifetime. The SQLite index gets the same owner and DACL checks.
The trusted database remains outside the workspaces that a future OpenShell
sandbox may mount. This unit does not publish Windows work paths or admit
intake, approval or execution.

The implementation uses Microsoft's [CreateFileW directory and reparse-point
rules](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew),
[CreateDirectoryW security attributes](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createdirectoryw),
and [handle-based security descriptor operations](https://learn.microsoft.com/en-us/windows/win32/secauthz/security-descriptor-operations).

## Checks on 2026-12-16

- `cargo.exe +1.100 check --lib` through
  `bash ~/.local/bin/with-build-slot` passed for an earlier working-tree
  revision in 2m58s. The task-specific native target is
  `C:\Users\catow\AppData\Local\decepticon-quantum-target`. The current
  split commit needs a fresh check before a PR can be ready for review.
- A native `cargo.exe +1.100 test --locked --lib work_store::` attempt failed
  at test compilation. Existing `references/hydrate.rs` tests imported
  `std::os::unix` on Windows. The portable defaults test remains enabled;
  only the fake-shell tests are now Unix-only. This is a test-compilation
  prerequisite, not a runtime behavior change.
- The focused native test retry and the Linux focused work-store test were
  deferred by the shared build slot with exit 75. It measured Windows C:
  at 4.7 GiB free against a 5 GiB minimum and WSL at 755 GiB free against
  a 20 GiB minimum. The verified native target was preserved.
- `cargo +1.100 fmt --all -- --check` and `git diff --check` passed after
  the split.
- `tests/work_store_private_windows.rs` now checks the protected DACL and
  current-owner/SYSTEM full-access entries on the home, state, engagements,
  and SQLite paths. The first exact-head native run compiled in 1m06s, then
  failed 0/1 because `WorkStore::open` rejected `engagements/index.sqlite`
  as `UnsafePath`.
- A disposable native Windows ACL fixture showed that a newly created file's
  owner matches the current token user SID. When given the original protected
  `OICI` DACL, Windows reported `D:PAI(A;;FA;;;SY)(A;;FA;;;user)` for the
  file: it removed both inheritance flags. The runtime now uses inheritable
  ACEs for directories and non-inheritable ACEs for SQLite files, while
  retaining the owner, reparse-point, protected-DACL and exact-ACE checks.
  The integration test now asserts those ACE flags.
- C: reached 1.8 GiB free after native compilation. Reversible NTFS
  compression of generated `.rlib`, `.rmeta`, `.pdb`, `.o` and `.lib` files
  in the task-specific target recovered it to 3.53 GiB. The latest test
  executable and source evidence were preserved. The shared build slot's
  5 GiB C: minimum still blocks a corrected native rerun; no pass is claimed.

The corrected ACL behavior has not been executed at the final commit. After
C: recovers, rerun the native integration test, native work-store tests and a
current-head check through the shared slot. Then rerun the Linux focused
work-store tests and Clippy. This branch is not yet merge-ready.
