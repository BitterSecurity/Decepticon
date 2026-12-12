# Windows credential placeholder verification

## Scope

Issue [#1319](https://github.com/BitterSecurity/Decepticon/issues/1319): Docker
Compose interprets Windows `NUL` as an undefined named volume when an optional
host credential file is absent. Contributor PR
[#1320](https://github.com/BitterSecurity/Decepticon/pull/1320) replaced it with
an empty file under `DECEPTICON_HOME`; the original `os.WriteFile` call could
truncate a pre-existing file or follow a symbolic link. The reviewed fix
creates the placeholder exclusively, reuses only an existing zero-byte regular
file, and returns an error for a nonempty file or link. POSIX still uses
`/dev/null`.

## Executed checks

- A minimal Compose render with `CODEX_AUTH_VOLUME=NUL` failed with
  `service "app" refers to undefined volume NUL: invalid compose project`.
- A synthetic Windows absolute source path rendered as a bind mount. On the
  actual Decepticon `docker-compose.yml`, both optional credential mounts in
  `litellm` and `langgraph` rendered as bind sources with that path. This used
  the local Linux Docker Compose parser; a native Windows Compose invocation
  is still to be measured. The temporary `.env.example` symlink was removed.
- A second render used a real, newly created zero-byte `.empty-credential`
  file under a disposable Windows `%TEMP%` directory. The actual Compose file
  rendered all four credential mounts in `litellm` and `langgraph` as bind
  sources pointing to that exact Windows path. The file, directory and
  temporary `.env` symlink were removed after verification.
- The parent revision `cd191c7e` ran the exact new regression tests and failed
  as expected: `TestCredentialMountFallbackWindowsPreservesExistingFile`
  reported `nonempty existing file must be rejected`, and
  `TestCredentialMountFallbackWindowsRejectsSymlink` reported
  `symlink placeholder must be rejected`. The temporary RAM worktree was
  removed after confirming its only change matched the tracked test file.
- The fixed revision `361f22d0` passed the focused credential fallback and
  desktop native account selection tests on Linux with Go 1.25.8. `gofmt`
  and `git diff --check` passed.
- The full launcher `go test -mod=readonly -count=1 ./cmd` passed locally in
  30.933 seconds through the shared build slot.
- After adding a Windows junction regression, the affected Linux
  `TestCredentialMountFallbackWindows*` cases passed through the shared slot.
- A Windows `amd64` launcher test binary was cross-compiled from the updated
  source with the repository's Go 1.25.8 toolchain. Its SHA-256 was
  `2dac4acee7d599272b4a06704f75b527abd6e55f76f352121cbe83dc44d991db`
  (27,029,504 bytes). Running it on the Windows host passed the desktop native
  account selection test and the Windows placeholder creation, existing-file
  preservation, empty-file reuse and junction rejection tests. The POSIX
  fallback test also passed. The file-symlink test skipped on Windows because
  this account lacks symbolic-link creation privilege; the same test passed
  on Linux with `goos="windows"`. The native Windows junction case exercised a
  reparse-point path without requiring that privilege.

## Pending checks

The local Linux and Windows host checks are complete. A native Windows Docker
Compose CLI was unavailable, so the actual Compose render above used the
installed Linux Docker Compose parser with a synthetic Windows path. Real
startup with a Windows Docker daemon remains unmeasured; the verified claim is
that the generated path is a bind source and the launcher does not overwrite
existing user data. Keep that limitation visible in the PR.
