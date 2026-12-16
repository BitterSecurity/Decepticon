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

`publish_or_verify` is 53 physical lines because staging, no-replace
publication, identity verification and collision cleanup share one held-parent
operation. The collision branch accepts only an already private directory with
the expected marker and propagates stage cleanup errors; splitting this flow
would separate the success decision from its handle and cleanup lifetime.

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

- Final native runs used the shared build slot, Windows Cargo 1.100 and
  `C:\Users\catow\AppData\Local\decepticon-quantum-target` with four jobs.
  The tested source commit was `ae0d9263a83431ef454ffd640e97d6a4459a324a`.
- `cargo.exe +1.100 test --locked --lib work_store:: -- --nocapture` passed
  **10/10** in the Windows test profile. It exercised native publication,
  private workspace and state ACLs, no-replace conflict and reopening.
- `cargo.exe +1.100 test --locked --test work_store_private_windows -- --nocapture`
  passed **5/5**. It checked that provisioning leaves an existing home ACL
  unchanged, plus private index/sidecars and rejection of hardlinked SQLite
  files before SQLite accesses them.
- `cargo.exe +1.100 test --locked --test work_store_windows -- --nocapture`
  passed **5/5**. An occupied final path was preserved and final or parent
  junctions were rejected without writing through them. Removing a published
  marker and reopening moved the work to `NeedsAttention`; two works retained
  distinct workspace and trusted-state paths and owner markers across reopen.
- An earlier Windows integration run passed 1/3 because two `mklink` fixtures
  failed before runtime code. Passing separate `cmd.exe` arguments from a local
  C: working directory fixed the fixtures. An earlier native unit run passed
  9/10; the success path returned Windows error 87 from the relative rename
  form. The measured absolute rename fix passed all final native tests.
- The initial native unit test compilation exposed pre-existing Unix-only
  fake-shell tests in `references/hydrate.rs`. This branch gates those tests
  to Unix and preserves the portable test on Windows. A temporary C: free
  space shortage made the shared slot return 75; transparent compression
  preserved the Windows target. The offline Rust 1.100 `rust-docs` component
  was removed with rustup under the build lock to recover 578,871,296 bytes
  without changing `rustc` or `rust-std`; final native tests then ran. This
  removes local offline Rust documentation until reinstalled. The Windows
  test configuration emitted one unrelated `references::fetch::Git::at`
  dead-code warning.
- `cargo +1.100 fmt --all -- --check` and `git diff --check` passed at
  `ae0d9263a83431ef454ffd640e97d6a4459a324a`.
- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --lib
  work_store:: -- --nocapture` passed **17/17** on Linux at the same source.
  `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime
  --lib -- -D warnings` passed. Both used the shared build slot and the
  Git-common Cargo target.
- Relative to PR #1397 head `a4d5f281`, this unit changes nine files and
  347 raw runtime Rust lines (341 added, six deleted); tests and docs are
  outside that runtime count.

## Scope and recovery

The exact source propagates temporary-stage cleanup errors and maps a missing
owner marker to `UnsafePath` so the work enters `NeedsAttention`. Independent
review found no remaining code blocker. No desktop integration or package test
is claimed by this path-publication unit.

The cited Win32 rename documentation does not establish a parent-directory
flush guarantee. A crash after rename and before the
SQLite state transition remains recoverable from the committed
`Provisioning` row. If a later filesystem loss leaves an `Interviewing` row
without its path, the next admission fails closed into `NeedsAttention`.
