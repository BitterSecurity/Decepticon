# Host work path state transition, 2026-12-16

This change completes the Linux work path publication sequence after the
schema migration and filesystem publisher. `WorkStore::provision` loads the
persisted owner nonce, derives the exact work paths, publishes or reopens both
owner-marked directories, rechecks their held handles, then conditionally
changes `Provisioning` to `Interviewing`. Existing `Interviewing` works are
rechecked without creating paths. Unsafe path conflicts move the work to
`NeedsAttention` and do not replace occupied or symlinked paths.

## Local verification

| Command | Result |
| --- | --- |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_state_transition` | 4 passed: private separate paths and reopen, interrupted publication recovery with the same marker, occupied/symlinked final paths, and directory/marker permission tampering. |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_store` | 11 passed, including schema migration and concurrent create/retry. |
| `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --tests -- -D warnings` | Passed. |
| `bash scripts/dev-rust.sh fmt --all` and `git diff --check` | Passed. |

The interruption test creates valid marked paths, removes the trusted-state
directory before the database transition, and confirms a reopened WorkStore
recovers it. It does not simulate power-loss durability. The API is a trusted
host operation; `Interviewing` is not an execution grant. A future intake
service must reopen and bind trusted directory handles before model or sandbox
work. Windows publication fails closed. No desktop package, live OpenShell,
RoE approval or one-sandbox run is verified here.
