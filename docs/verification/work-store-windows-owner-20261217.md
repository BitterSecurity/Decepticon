# Windows WorkStore ownership verification

## Reproduction

The exact native Windows run of unmodified `main` `6326f22b` compiled and failed all 11 `work_store` integration tests before SQLite initialization. Each failure rejected a newly created `state` directory as `UnsafePath`. [Main run](https://github.com/BitterSecurity/Decepticon/actions/runs/50063272914).

A temporary diagnostic build `611526ed` measured the directory owner as `S-1-5-32-544` (Administrators) and the current token user as the runner account SID. [Diagnostic run](https://github.com/BitterSecurity/Decepticon/actions/runs/50063902250). [Windows uses the token's default owner](https://learn.microsoft.com/en-us/windows/win32/secauthz/owner-of-a-new-object) for new objects when the security descriptor supplies no owner; the original WorkStore descriptor supplied only a DACL. `verify_owner` intentionally required the current user.

## Fix progression

The first fix `652d2d21` supplied the current-user owner when creating trusted directories and the SQLite index. The native suite improved to 5 passed and 6 failed. Remaining `UnsafePath` failures identified SQLite WAL and legacy workspace/state paths whose files were created through standard APIs with the token's default owner. [First-fix run](https://github.com/BitterSecurity/Decepticon/actions/runs/50065422351).

The follow-up normalizes a path owned by the *current token's* default owner to the current token user while protecting it. Paths owned by any other SID remain rejected. A held file handle still rejects reparse points, hardlinked files, and replacement while the security descriptor is changed. After normalization, the path must have the exact current-user owner and the protected private ACL. Read-only verification keeps the strict owner check.

## Current-head verification

Native Windows [exact-commit run](https://github.com/BitterSecurity/Decepticon/actions/runs/50066989474) at `09f6cadf`: the full `work_store` integration suite passed 11/11 in 1.66 seconds. The separate repeated concurrent-initialization test failed on its first attempt with SQLite `database is locked`. The same race is the scope of draft PR #1523; this owner fix does not serialize SQLite WAL initialization. This workflow therefore ended in failure after the passing full suite, and is not represented as a passing run.

`cargo fmt --all` and `git diff --check` passed locally. The local focused Cargo check was attempted through `scripts/dev-rust.sh --focused`; the shared build coordinator returned 75 before compilation with C: 2.0 GiB free against the 5 GiB floor. Independent source review of the first fix and owner normalization found no concrete defect. This record does not claim a native installer or user-facing desktop run.
