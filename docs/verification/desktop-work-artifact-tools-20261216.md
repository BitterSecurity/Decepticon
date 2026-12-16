# Claimed desktop work artifact tools — local verification

The work coordinator exposes inspection and four artifact mutation tools through a graph-owned eligibility mode. Legacy API graphs still require a valid search session. Graphs without a bound publisher do not register mutation tools. The coordinator registers the existing four artifact mutation tools with a publisher bound to the claimed work's `WorkToolScope`. Specialists retain their existing tool sets. The publisher requires the exact `/workspace` graph marker, canonical positive immutable revision path, and matching snapshot document UUID and revision before calling the bound daemon. The daemon client validates the response path and status, and its transport checks the live admission receipt on each request.

This work publishes inside the admitted sandbox. It does not import snapshots into the host WorkStore or emit Finding and Evidence run events; the desktop Findings view has no new result source yet.

## Local checks

- Correction: fixed the eligibility guards in model visibility, tool wrapper, and tool closures; repaired the artifact graph test fixture to use the production registration path.
- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml`: passed after correction.
- `git diff --check`: passed after correction.
- `bash scripts/dev-rust.sh --focused check -p quantum-agent`: exit 75 before compilation. The shared coordinator measured Windows C: at 0.6 GiB free (5 GiB required), WSL at 748.1 GiB free (20 GiB required). No bypass.


- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all`: passed.
- `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`: exit 75 before compilation. The shared build coordinator measured Windows C: at 0.6 GiB free versus 5 GiB required; WSL had 748.1 GiB free versus 20 GiB required. The slot was not bypassed.
- `python3 -m pytest -q packages/decepticon/tests/unit/backends/test_immutable_publication.py`: could not collect because the local Python environment lacks `deepagents`.

The focused Rust test and a live admitted OpenShell run remain unverified. This change is not yet merge qualified.
