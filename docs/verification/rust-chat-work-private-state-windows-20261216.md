# Native Windows private work state, local verification

This unit prepares the native Windows host store. `WorkStore::open` opens each
existing home-path component without following a reparse point and without
sharing delete access. It preserves an existing home directory's ACL, but
creates a new home with a private DACL. It protects `state` and
`state/engagements` for the current user and SYSTEM, verifies their owner and
DACL from open handles, and holds those validated handles for the store's
lifetime. The SQLite index is created or checked through a held, no-follow
handle before SQLite opens it. Existing WAL and SHM sidecars are checked first;
new ones inherit the protected parent directory's private ACEs. Existing
rollback journals receive the same preflight. Missing parents of a nested home
are created privately while existing ancestors keep their ACLs.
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
  5 GiB C: minimum blocked a corrected native rerun at that time.

## Corrected source and current native evidence

- `39bb86cade977ce52e0142990fcddc1d05c22d10` added the pre-SQLite
  index guard and hardlink rejection. Its exact-head native integration run
  passed the private ACL test but failed a new hardlink test assertion that
  compared a raw Windows temp path with the canonical `\\?\` path. The test
  expectation was corrected without changing the runtime guard.
- A native `--lib work_store::` run at that earlier head passed 7/8 tests.
  The remaining test compared the same raw and canonical paths; the assertion
  now uses the canonical home.
- `c6784ea1` also preserves an existing home ACL, keeps the validated
  directory handle instead of dropping and reopening it, and checks existing
  `index.sqlite-wal` and `index.sqlite-shm` before SQLite migration. SQLite
  normally [deletes WAL sidecars on final close](https://sqlite.org/wal.html),
  so the service does not hold no-delete handles on those sidecars for its
  lifetime. New sidecars inherit the protected parent ACL.
- At exact source head `c6784ea1`, the Windows command
  `cargo.exe +1.100 test --locked --test work_store_private_windows -- --nocapture`
  ran through `with-build-slot` against
  `C:\Users\catow\AppData\Local\decepticon-quantum-target` and passed **4/4**:
  current-owner/SYSTEM ACL and new sidecar privacy, unchanged existing home
  ACL, and rejection of existing hardlinked index and WAL before SQLite.
  It completed in 36 seconds of Cargo test profile work.
- At the same exact source head, the Windows command
  `cargo.exe +1.100 test --locked --lib work_store:: -- --nocapture` ran through
  `with-build-slot` against the same native target and passed **8/8**. Cargo
  reported one unrelated dead-code warning in the Windows test configuration
  for `references::fetch::Git::at`.
- `7a1e5825` extends preflight to `index.sqlite-journal` and safely creates
  missing nested home parents. At that exact source head, the Windows
  integration command above passed **5/5** through the shared slot, including
  hardlinked `-wal`, `-shm` and `-journal` rejection and preservation of an
  existing ancestor ACL. The native `--lib work_store::` command also passed
  **8/8** at this exact source head, with the same unrelated test-only
  `references::fetch::Git::at` dead-code warning.
- The final source diff relative to `bd83fd53` has 434 raw changed lines in
  `work_store.rs` and `windows_security.rs`. Filtering blank and comment lines
  gives 396 changed Rust code lines (387 added, 9 deleted), within
  `QUALITY_BAR`'s 400 runtime-code line cap. The 10 added lines in
  `references/hydrate.rs` are test-only Windows compilation guards.
- After the earlier 8/8 run, C: had 5,031,436,288 bytes free (4.69 GiB). The shared
  slot requires 5 GiB. Reversible target compression restored headroom without
  deleting artifacts. On final source head `7a1e5825`, `bash scripts/dev-rust.sh
  --focused test -p decepticon-quantum-runtime --lib work_store:: -- --nocapture`
  passed **17/17** Linux tests, and `bash scripts/dev-rust.sh --focused clippy
  -p decepticon-quantum-runtime --lib -- -D warnings` passed. The Linux Cargo
  target was the repository Git-common target selected by `scripts/dev-rust.sh`.
- `cargo +1.100 fmt --all -- --check` and `git diff --check` passed. The source
  is unchanged by the later documentation update.

Independent final review of `45860a65` found no merge-blocking defect and
recounted 396 runtime-code lines across eight changed files. The reviewer did
not rerun the tests. The work path publication branch is separate and unverified.
