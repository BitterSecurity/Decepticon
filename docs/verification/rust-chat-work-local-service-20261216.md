# Private local chat work service verification

This unit adds a dedicated private loopback service for the existing
`WorkStore`. It does not claim desktop UI integration or an agent run.

## Local checks on 2026-12-16

- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime
  --test work_service_local` passed 2/2 on Linux through the shared build slot.
  It exercised an actual loopback listener, denied unauthenticated reads and
  writes, a first-turn retry and conflicting reuse, explicit path provisioning,
  restart recovery, two-work isolation and a real `work_server` process that
  starts only after the exact 32-byte stdin secret and EOF. The process test
  reads its bound port from the flushed JSON startup line after port-zero
  binding and connects to that process without reserving a port first. It
  also tests a 6,292,260-byte manually escaped request and the uniform HTTP
  body cap. The escaped message exceeded the old 1,049,000-byte transport cap and
  succeeded under the new bounded cap. A 31-byte secret exited before serving.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`
  passed on Linux through the shared slot.
- Focused `clippy -p decepticon-quantum-runtime --lib -- -D warnings` and
  `clippy -p decepticon-quantum-runtime --test work_service_local -- -D warnings`
  passed on Linux through the shared slot.
- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check`
  and `git diff --check` passed.

The first native Windows attempt used `env CARGO_TARGET_DIR=... cargo.exe`
from WSL. WSL did not pass that variable to the Windows process, so Cargo
compiled in a new UNC-backed target under this worktree. OpenShell's protoc
build then failed to open a generated descriptor path. This is an execution
environment failure before this crate compiled or any test ran. The corrected
native command sets `$env:CARGO_TARGET_DIR` inside PowerShell and uses the
existing `C:\Users\catow\AppData\Local\decepticon-quantum-target` through
the shared build slot. The source-stage native run passed 2/2 in 3m29s.

After the native source-stage pass, the final Linux test first returned
build-slot exit 75 at C: 3.6 GiB and WSL 755.1 GiB free. Under both the shared
storage and build locks, NTFS compression of 475 generated files in the
existing Windows target recovered C: from 3,841,777,664 to 5,388,877,824 free
bytes. The files, including the verified native binary, were preserved.
The final Linux 2/2 integration, package check, library and test Clippy,
format, and diff checks then passed on the source with the 1,024-byte JSON
envelope allowance and exact boundary case.

The final native Windows run used the same C: target and shared build slot.
`cargo.exe +1.100 test --locked --test work_service_local -- --nocapture`
passed 2/2 in 43.86s. Its output named the C: target path and the native
`.exe` test artifact. It exercised the real binary startup, private protocol,
maximum escaped JSON envelope and 413 response beyond the body cap. No Tauri
host or rendered desktop flow was part of this unit.

The final native build left C: 4,572,909,568 bytes free. Under the same
storage and build locks, 26 newly generated target artifacts were NTFS
compressed without deletion, recovering C: to 4,887,629,824 bytes. This is
below the coordinator's 5 GiB admission floor for another heavy build, so a
subsequent build would need measured storage recovery. The native test binary
and shared cache were retained. The failed first native attempt also created
a disposable WSL worktree-local `target/`; the environment rejected recursive
deletion of that generated directory, so it remains for the normal storage
timer rather than being treated as verified output.

After merging remote `main` at `2436796bfdc0ad88ceed9f416881605f9c58c4a5`,
the focused Linux localhost suite passed 2/2 again. The native Windows suite
also passed 2/2 against the merged source with the shared C: target and a
Windows `.exe` test artifact. The first native command from the repository
root found no `Cargo.toml` and compiled nothing; the corrected command from
`runtime/quantum-agent` passed.
