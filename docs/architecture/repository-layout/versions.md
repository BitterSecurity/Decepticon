# Versions and public compatibility

[Repository layout index](README.md)

## Current evidence

At `810b8047`, [VERSION](../../../VERSION) records `3.0.0`. The
[release policy](../../../RELEASE.md) uses that final version as the development
base and derives released package versions from the Git tag. The root
[Cargo workspace](../../../Cargo.toml) has no shared package version yet.

In the current integration branch, the
[development metadata checker](../../../scripts/maintenance/dev_versions.py)
keeps the unstamped Go launcher's displayed `3.0.0-dev` synchronized with the
Python, TUI, Rust, Docker and Compose development fields. Its internal `dev`
sentinel still selects source-only start and update behavior. The
[GoReleaser configuration](../../../clients/launcher/.goreleaser.yml) stamps
the exact release tag over the launcher's version variable. The installed stack
version remains a separate value in the launcher's `.version` file.

The [channel guide](../../update-channels.md) defaults to `latest`, the newest
final release. It describes a seven-day delay for `stable`. Image promotion
also requires approval. The [approval record](../../../.github/stable-approval.json)
says `hold` at this revision. That record alone cannot identify the image
currently served by a registry.

### Why record the dependency revision?

Both Quantum Agent [revisions](https://github.com/BitterSecurity/QuantumAgent/compare/5df85b1707a9eada56995a9799741969d754faec...a966a888407f3012962a2313ecbbb83d7ff0890e)
declare `0.0.5`. The later revision adds [conditional thread edits](https://github.com/BitterSecurity/QuantumAgent/blob/a966a888407f3012962a2313ecbbb83d7ff0890e/crates/quantum-agent-api/tests/thread_conditions.rs)
and [pagination tests](https://github.com/BitterSecurity/QuantumAgent/blob/a966a888407f3012962a2313ecbbb83d7ff0890e/crates/quantum-agent-api/tests/thread_page_order.rs).
At 12:39 UTC on 2027-01-02, GitHub listed only [tag v0.0.4](https://github.com/BitterSecurity/QuantumAgent/tags).
The crates.io index listed only `0.0.1` for the [API](https://crates.io/crates/quantum-agent-api)
and [SDK](https://crates.io/crates/quantum-agent-sdk). A manifest version alone
cannot establish whether a consumer has those changes.

### Conversation data at the two revisions

The [OSS lockfile](../../../crates/agent/Cargo.lock) now lives under `crates/agent`.
At [d38b9f6d](https://github.com/BitterSecurity/Decepticon/tree/d38b9f6d23fe80b54aeb8b8de95ab9e6fea3ef3b),
its source path was `runtime/quantum-agent/Cargo.lock` and it
pins `5df85b17`. Its [identity cases](https://github.com/BitterSecurity/QuantumAgent/blob/5df85b1707a9eada56995a9799741969d754faec/crates/quantum-agent-api/tests/thread_ids.rs)
are unchanged at `a966a888`. The latter revision's [unreleased changes](https://github.com/BitterSecurity/QuantumAgent/blob/a966a888407f3012962a2313ecbbb83d7ff0890e/CHAGELOG.md)
include ordering tied records, identifying a full final page and rejecting
stale conditional edits. These are source observations. Check the actual
store and client together before claiming support. In particular, an older
client may omit the edit condition. See [the ownership decision](../../adr/0027-assign-conversation-data-ownership.md).

## Proposed policy

### Version ownership

- Give product crates a shared development version in
  `[workspace.package].version`, for example `3.0.0-dev`. Generate equivalent
  language-specific values such as Python's `3.0.0.dev0`. Keep `VERSION` as
  the last final release for existing readers until compatibility tests cover
  their replacements. Check the two values agree after each final release.
- Keep immutable release tags authoritative for published versions. Record
  the source commit, dependency revisions, package checksums and image digests
  together. Require evidence from compatibility tests for each advertised
  feature, including edits from two clients and a full final page of history.
- Version the public API independently of product and downstream deployment
  releases. Publish the supported API versions and tested SDK versions with
  each release.

### Channels

| Selection | Proposed behavior |
| --- | --- |
| Exact version | Take precedence over a channel and verify the matching release record. |
| `stable` | Default for new installations. Select the last explicitly approved final release. |
| `preview` | Require opt-in. Select a published prerelease from a tested revision. |
| `latest` | Preserve the newest-final meaning for existing consumers. Announce any future retirement separately. |

All clients should read the same verified channel record. On hold, retain the
last approved target. If no approved target can be verified, keep any installed
version and report the problem. A fresh installation should offer an explicit
version choice. Record the [OCI digest](https://github.com/opencontainers/distribution-spec/blob/97274622c11112caa21efb8c52acca3c6b8fa7f1/spec.md#L73-L74)
for reproducible deployments.

### Public boundary

The [interface evidence register](external-interfaces.md) distinguishes source
routes and package names from independently tested consumer versions.

Guarantee documented HTTP requests, responses, errors, event formats and
exported data formats for each supported version. Test older clients against
newer releases. Removing fields, requiring new inputs or changing edit conflict
semantics requires a new contract version and a migration notice. See
[GitHub's API compatibility criteria](https://github.com/github/docs/blob/42fad8b6b5dc797ce1d89824228c5ef51e6b315e/data/reusables/rest-api/about-api-versions.md#L3-L22).

Keep new internal crates [unpublished](https://github.com/rust-lang/cargo/blob/66d2331b9585c8cd024647779500f951a989f24e/doc/book/src/reference/manifest.md#L466-L483).
Support explicitly published SDKs through their documented APIs. Source paths,
private Rust types and database tables may change during refactoring. Preserve
existing documented installation paths and data formats until a tested
migration is available.
