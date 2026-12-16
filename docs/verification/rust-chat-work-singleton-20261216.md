# Local work service single-instance verification

This unit makes each `work_server` hold an exclusive OS lock on the protected
`state/engagements/.work-server.lock` file for its process lifetime. It does
not connect Tauri, approve RoE, start an agent, or create a sandbox.

## Local checks on 2026-12-16

- Linux `bash scripts/dev-rust.sh --focused test -p
  decepticon-quantum-runtime --test work_server_singleton` passed 2/2 on the
  final source through the shared build slot. A real first server announced
  its port; a second process using the same home exited with the expected
  `ServerAlreadyRunning` error and no port; a distinct home ran concurrently;
  and the first home restarted after process exit. A symlinked lease path was
  rejected without changing its target or announcing a port.
- Native Windows `cargo.exe +1.100 test --locked --test
  work_server_singleton -- --nocapture` passed 1/1 through the shared slot
  using `C:\Users\catow\AppData\Local\decepticon-quantum-target`. The test
  artifact was a Windows `.exe`; the same process cases passed. The final
  run compiled in 26.29s and the test took 1.78s.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`
  passed through the shared slot. Focused library and
  `work_server_singleton` Clippy with `-D warnings` passed. `cargo fmt
  --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` and
  `git diff --check` passed on the final source.

The first Windows native test passed 1/1 before the stderr assertion and
Unix-only symlink test were added. A later Windows rebuild failed at `link.exe`
with `STATUS_IN_PAGE_ERROR (0xc0000006)` after C: free dropped to about 5.02
GB. The next run after measured space recovery passed 1/1; this linker
failure did not produce a test result and did not reproduce.

After merging remote `main` at `2436796bfdc0ad88ceed9f416881605f9c58c4a5`,
the focused Linux process suite passed 2/2 and library Clippy with
`-D warnings` passed again. The native Windows process suite passed 1/1
against the merged source using the same C: target; its test binary was a
Windows `.exe`. The first merged-source Windows command ran from the
repository root, where there is no `Cargo.toml`; it compiled nothing. The
corrected command ran from `runtime/quantum-agent` and passed.

## Storage coordination

The first focused Linux attempt returned build-slot 75 with Windows C: 4.8 GiB
free and WSL 755.0 GiB free. The existing C: Cargo target contained no
uncompressed generated file above 256 KiB. Under the shared cleanup and build
locks, five inactive Manul rollback-test executables in Windows Temp were
NTFS-compressed, recovering 134,569,984 bytes. Two inactive app-data copies
of Manul's `codex.exe` were then NTFS-compressed, recovering another
355,680,256 bytes. The files were retained; no source or shared cache was
removed. C: rose above the 5 GiB admission floor and the focused Linux and
Windows gates ran. A Tauri host build later reduced C: below the 5 GiB floor.
Further reversible compression under the same locks covered 151 large Codex
runtime-cache files (380,755,968 bytes recovered), the inactive Manul app
and Node binaries (60,649,472 bytes), four inactive Manul app-data runtime
binaries (81,235,968 bytes), 40 new Windows Cargo target artifacts
(479,444,992 bytes), and 1,262 small Codex runtime-cache files
(107,724,800 bytes). The files were retained; no source or shared cache was
removed. This compression is transparent and reversible.

## Limit

The lock coordinates participating `work_server` processes. On Unix, a
same-user process could forcibly unlink or replace the lock file and create
another inode. The lock is not an authority boundary against that action.
If a Tauri parent dies while its `work_server` child survives, the child keeps
the lease. Parent-death supervision is a separate lifecycle unit.
