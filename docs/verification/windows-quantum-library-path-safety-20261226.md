# Native Windows Quantum library path-safety verification

## Scope

Issue [#1747](https://github.com/BitterSecurity/Decepticon/issues/1747): the native Windows `quantum-agent` library suite failed on path canonicalization, slash serialization, POSIX workspace identity, and event-log locking. Windows Defender quarantine of two shipped skill files is recorded separately from those code defects.

This record covers native Windows Rust 1.101.0 against `main` `1e19dcc42fd490c79ddffbc7c6c215f7e10af394` and the four-file runtime patch on branch `cursor/windows-path-safe-5ecb`.

## Baseline on unmodified main

```text
cargo test --locked --lib --manifest-path runtime/quantum-agent/Cargo.toml
```

Result on `1e19dcc4`: 591 passed, 14 failed, 14 ignored.

Failed groups:

- `event_log`: 4 failed. Non-Unix `open_event_file` returned `Kind(Unsupported)`. Canonical `\\?\` paths did not match the expected workspace.
- `references::methodology`: 1 failed. Nested chapter paths used `\` where the contract expects `/`.
- `references::poc`: 3 failed. `file://` markers used Windows separators.
- `sandbox::roe`: 2 failed. POSIX fixtures such as `/tmp/decepticon-policy-fixture` were rejected as `Unsupported workspace path`.
- `sandbox::work_reconciliation`: 3 failed with `NeedsAttention` after the same POSIX identity rejection.
- `run_controls::summarization`: 1 failed because `events.jsonl` was never created.

The shipped-skill tests did not fail this baseline because the two Defender-targeted files were readable at that moment.

## Patch

- Strip Windows `\\?\` prefixes after canonicalize, then confine the event log to the allowed root.
- Open `events.jsonl` with read plus append so `File::lock` can take an exclusive lock, reject reparse points and hard links, and keep concurrent writers on complete JSON lines.
- Serialize methodology chapter paths and PoC `file://` markers with `/`.
- Stamp the methodology cache with each markdown file's modified time and length so a new file still invalidates the cache when the directory timestamp does not change.
- Keep POSIX virtual workspace strings as platform-independent identity on Windows so recorded sandbox digests still match.

## Current-head verification

After the patch, the same native Windows host ran:

```text
cargo test --locked --lib -- event_log
cargo test --locked --lib -- references::methodology
cargo test --locked --lib -- references::poc
cargo test --locked --lib -- sandbox::roe
cargo test --locked --lib -- sandbox::work_reconciliation
cargo test --locked --lib -- summarization
cargo test --locked --lib
cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check
cargo clippy --locked --all-targets --manifest-path runtime/quantum-agent/Cargo.toml -- -D warnings
```

Focused results: event_log 10/10, methodology 7/7, poc 5/5, roe 3/3, work_reconciliation 5/5, summarization 6/6. The extra event_log tests are the Windows symlink and hard-link cases.

Full library suite: 607 passed, 0 failed, 14 ignored. `cargo fmt --check` and Clippy `-D warnings` exited 0.

`make quality` and `make smoke` were not run. This host has no Docker. Hosted CI is not claimed.

## Defender fixture, recorded separately

Windows Defender has previously removed these tracked files after a native run:

- `packages/decepticon/decepticon/skills/shared/defense-evasion/SKILL.md`
- `packages/decepticon/decepticon/skills/standard/exploit/web/file-upload/SKILL.md`

Those removals produced Windows error 225 while the skill audit read the files. No Rust path in this change deletes either file. A local Windows run needs both files restored, or an administrator exclusion for this checkout, before treating a skill-audit failure as a code defect.

After this verification pass both files were present:

- defense-evasion SHA-256 `546E088500324CFA32E5D032132CF6805CB7981E8F67EC4664513CDAFEBC1512`
- file-upload SHA-256 `A750D64F757764BEFE9729812205A15B4FE33EDBB95A4A363455C812A6B33930`

The passing skill tests were `skills::tests::shipped_skill_name_and_description_match_yaml_parser` and `skill_audit::tests::shipped_specialist_contracts_cover_every_supported_lane`.
