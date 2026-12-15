# Native Windows chat work paths, local verification

This unit extends the first-message work store with native Windows path
publication. It keeps `workspace/<work-id>` separate from
`state/engagements/<work-id>`, preserves the existing owner marker and state
machine, and creates no RoE, run or OpenShell sandbox.

The Windows code opens each existing path component with a directory handle
that refuses reparse points and does not share deletion. It holds the home,
state and engagements ancestors while SQLite is open. Existing home ACLs are
preserved; app-owned state and workspace descendants get a protected DACL for
the current user and SYSTEM. The trusted SQLite index and its sidecars are
checked before SQLite opens them. The code reads the owner, protected flag and
DACL back from handles. Staging uses a random name and the existing
work marker; `SetFileInformationByHandle(FileRenameInfo)` sets
`ReplaceIfExists=false` with an absolute destination while the validated
parent remains open without delete sharing. The final
path's volume and file ID must match the staged directory. Path identity and
marker checks repeat before the state advances to `Interviewing`.

The API choices follow Microsoft's [CreateFileW directory and reparse-point
rules](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew),
[FILE_RENAME_INFO no-replace and RootDirectory contract](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_rename_info),
[FILE_ID_INFO identity contract](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_info),
and [handle-based security descriptor operations](https://learn.microsoft.com/en-us/windows/win32/secauthz/security-descriptor-operations).

On Windows `10.0.26200.0` with NTFS C:, a disposable P/Invoke fixture kept the
source and parent handle access, byte layout and no-replace flag fixed. The
relative destination with non-null `RootDirectory` returned error 87; a
relative destination with NULL root returned 17; absolute and `\\?\C:`
absolute destinations with NULL root succeeded. An occupied absolute
destination returned 183 and left the source intact. The fixture was removed.

## Checks on 2026-12-16

- Native Windows `cargo.exe +1.100 check --lib` through
  `bash ~/.local/bin/with-build-slot` passed in 2m58s. The task-specific target
  is `C:\Users\catow\AppData\Local\decepticon-quantum-target`. This check
  compiled an earlier Windows source revision. Handle lifetime and tests were
  strengthened afterward, so the final branch still needs a fresh check.
  `cargo check` did not execute the path operations.
- The first native `cargo.exe +1.100 test --locked --lib work_store::` compiled
  dependencies, then failed before running tests because pre-existing
  `references/hydrate.rs` tests imported `std::os::unix`. This branch keeps
  the portable defaults test on Windows and gates only the fake-shell tests to
  Unix. This is a Windows test-compilation prerequisite, not a runtime change.
- The immediate native test retry was deferred by the shared build slot with
  exit 75. It measured Windows C: at 4.7 GiB free against a 5 GiB minimum and
  WSL at 755 GiB free against a 20 GiB minimum. The Linux focused work-store
  test command was deferred by the same C: gate. The verified Windows target
  was preserved. Native runtime behavior, Windows ACLs and the rename
  primitive remain unverified until a successful retry.
- `cargo +1.100 fmt --all` and `git diff --check` passed after these edits.

## Remaining gate

After measured C: recovery, rerun native `cargo.exe +1.100 test --locked
--lib work_store::` and `cargo.exe +1.100 test --locked --test
work_store_windows` through the shared slot. The tests must demonstrate a
successful native publication and reopen, exact private ACLs on both work
paths and the SQLite file, no replacement of an occupied final directory,
and rejection of final and parent junctions. Then rerun the Linux focused
work-store tests and Clippy. No merge-ready claim is supported before those
checks pass.

The cited Win32 rename documentation does not establish a parent-directory
flush guarantee. A crash after rename and before the
SQLite state transition remains recoverable from the committed
`Provisioning` row. If a later filesystem loss leaves an `Interviewing` row
without its path, the next admission fails closed into `NeedsAttention`.
