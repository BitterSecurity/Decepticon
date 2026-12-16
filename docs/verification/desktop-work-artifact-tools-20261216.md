# Claimed desktop work artifact tools — local verification

The coordinator registers the existing four artifact mutation tools with a publisher bound to the claimed work's `WorkToolScope`. Specialists retain their existing tool sets. The publisher requires the exact `/workspace` graph marker and canonical immutable revision path before calling the bound daemon. The daemon client validates the response path and status, and its transport checks the live admission receipt on each request.

This work publishes inside the admitted sandbox. It does not import snapshots into the host WorkStore or emit Finding and Evidence run events; the desktop Findings view has no new result source yet.

## Local checks

- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all`: passed.
- `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`: exit 75 before compilation. The shared build coordinator measured Windows C: at 0.6 GiB free versus 5 GiB required; WSL had 748.1 GiB free versus 20 GiB required. The slot was not bypassed.
- `python3 -m pytest -q packages/decepticon/tests/unit/backends/test_immutable_publication.py`: could not collect because the local Python environment lacks `deepagents`.

The focused Rust test and a live admitted OpenShell run remain unverified. This change is not yet merge qualified.
