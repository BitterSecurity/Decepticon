# Rust Quantum CI gate verification

The existing required `CI OK` status could pass after a Quantum Rust source
change without running Cargo. This change selects a Rust lane for runtime
source, its Dockerfile and workflow edits. The aggregate requires that lane to
succeed when selected.

## Local results on 2026-12-17

| Check | Result |
| --- | --- |
| `python3 -m unittest discover -s tests/ci -p 'test_*.py' -v` | 4 passed, including real workflow path selection and the actual aggregate shell for selected success, failure, skip and missing selection. |
| `uvx --offline ruff check` and `ruff format --check` on the affected Python test | Passed. |
| Workflow YAML parse, Rustfmt and `git diff --check` | Passed. |
| Rust 1.100 `check --locked --all-targets` through `scripts/dev-rust.sh` and the shared build slot | Passed on current main plus this CI change. |
| Rust 1.100 `test --locked --all-targets` through the same slot | 20 suites, 510 passed, 19 intentionally ignored, none failed. |
| Rust 1.100 `clippy --locked --all-targets -- -D warnings` through the same slot | Passed. |

Before the prerequisite protocol fix #1484, the same all-target run failed in
`quantum_local` because its closed capability enum rejected the operator API's
additive `roe-preflight` capability. The single test reproduced that failure.
#1484 fixed the client and merged before this gate was revalidated. The
aggregate test also verifies that a selected skipped or failed Rust job cannot
make `CI OK` pass.

The local checks exercise Cargo and the aggregate script. The hosted workflow
on the PR head must still confirm the job wiring and actionlint on GitHub's
runner before merge.
