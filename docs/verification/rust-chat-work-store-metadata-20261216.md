# Chat work display metadata and paths, 2026-12-16

This stacked change adds display-only rename and registered-work path lookup to
the host-owned `WorkStore` from PR #1380. The work ID and first message stay
unchanged when its title changes. A path lookup derives separate workspace and
trusted-state paths from the canonical host home and opaque work ID. It neither
creates nor mounts those paths; later provisioning must verify them before use.

## Local verification

| Command | Result |
| --- | --- |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_store` | 8 passed, including rename identity preservation, invalid title rejection, unknown ID behavior and path separation. |
| `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --tests -- -D warnings` | Passed. |
| `bash scripts/dev-rust.sh fmt --all -- --check` and `git diff --check` | Passed. |

This is a local metadata unit. It is not yet connected to the desktop, does
not make work directories or authorize execution, and does not prove Windows
path safety or live OpenShell isolation. PR #1386 can depend on these stable
paths but must verify them during provisioning and admission.
