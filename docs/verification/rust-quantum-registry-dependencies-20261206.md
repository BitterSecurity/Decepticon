# Quantum Agent registry dependency verification — 2026-12-06

PR: [#1253](https://github.com/BitterSecurity/Decepticon/pull/1253).

## Change

The experimental Decepticon Rust runtime depends on the published
`quantum-agent-harness`, `quantum-agent-api`, and `quantum-agent-sdk` crates at
exact version `0.0.1`. The API dependency still enables its `postgres` feature.
`Cargo.lock` records registry sources and checksums for all eight direct and
transitive Quantum crates. It no longer contains a BitterSecurity Quantum Git
source. The official OpenShell SDK remains pinned to its separate public Git
revision; this change does not alter that SDK or the default Python Compose
service.

## Local verification

- `cargo +1.100 metadata --format-version 1 --manifest-path runtime/quantum-agent/Cargo.toml`: resolved all eight Quantum crates from crates.io. The lockfile changed only their source and checksum fields.
- `cargo +1.100 check --locked --manifest-path runtime/quantum-agent/Cargo.toml`: passed with public registry packages; no source API changes were required.
- `cargo +1.100 test --locked --manifest-path runtime/quantum-agent/Cargo.toml --lib step_budget::tests --quiet`: 6 passed.
- `cargo +1.100 test --locked --manifest-path runtime/quantum-agent/Cargo.toml --quiet`: 272 library tests and six binary tests passed.
- `cargo +1.100 clippy --locked --manifest-path runtime/quantum-agent/Cargo.toml --all-targets -- -D warnings`: passed.
- `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --check` and `git diff --check`: passed.
- `docker build --progress=plain -f containers/quantum-agent.Dockerfile -t quantum-decepticon-registry-smoke:20261206 .`: passed through the shared build slot with ordinary cache reuse. The release Cargo step completed in 21m 33s. No SSH mount or private checkout was supplied. A second cached build also passed with an empty temporary `DOCKER_CONFIG`, so no Docker registry credentials were available to that invocation. Final local image ID: `sha256:0d2a87ea76adda2344b7858ad31aa13802bd0d0948ae9d68750957b4586ae5fb`.
- The image ran as UID/GID 10001. With a disposable local dummy model key, its health status became `healthy`; `GET /ok` returned `{"ok":true,"services":{}}`, and `POST /assistants/search` with `{"limit":100}` returned 21 registered assistants. The container and dummy key were removed after the smoke test.

Cargo build, test, Clippy, and Docker commands used the shared build-slot
coordinator. Windows C: free space was approximately 33 GiB before the Docker
build and 31 GiB after the image smoke.

## Limits

The Rust image remains a development image. The default Docker Compose service
still starts the Python LangGraph runtime; this dependency change does not
migrate checkpoints, enable the Rust server by default, or publish a release.
This smoke test checked health and assistant registration with a dummy key. It
did not run a model completion, admitted OpenShell workload, or checkpoint
migration; the prior public Git dependency image covered a local mock-model
completion separately in [PR #1244](https://github.com/BitterSecurity/Decepticon/pull/1244).
