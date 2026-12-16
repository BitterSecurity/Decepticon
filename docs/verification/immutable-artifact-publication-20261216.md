# Immutable artifact publication: local protocol stage

Issue: [#1396](https://github.com/BitterSecurity/Decepticon/issues/1396). Status: proposed, not released and not a complete fix.

## Root cause and contract

`artifacts/storage.py::_snapshot` checks whether a final path exists, then uses the generic `upload_files` operation. The daemon's `upload_files` writes directly to that final path. An interrupted write can leave partial bytes there; the next materialization treats the path as an immutable conflict and cannot recover. Rust Quantum's draft artifact publisher uses the same generic transfer contract, so the Rust port needs the same create-only primitive.

This change adds `/put_immutable` separately from mutable upload. On a Linux filesystem that supports `O_TMPFILE` and `linkat(AT_EMPTY_PATH)`, the daemon writes and fsyncs an unnamed inode, links it to the final name only if absent, then fsyncs the directory. Equal existing regular-file bytes return `already_identical`; different bytes return `conflict`. Parent directories are opened relative to the trusted configured workspace root with `O_NOFOLLOW`. Existing final symlinks and non-regular files are rejected. The configured root itself is trusted deployment configuration. Unsupported operating systems and filesystems return `unsupported`.

## Local evidence

The first committed test run failed 2/2 because `put_immutable` was absent. A later storage test failed because `_snapshot` still called read-then-upload. After implementation, 66/66 selected artifact, search and daemon-client tests passed locally using the existing Python environment; focused cases cover injected fsync failure and retry, parent/final symlinks, FIFO, concurrent different bytes, HTTP route, route ownership, response echo, and OpenShell-only snapshot selection. Ruff checks passed. This measures WSL ext4 behavior only.

After approved PRs #1395 and #1400 merged, this draft merged `main` at `2436796b` without rewriting its branch. The conflicts were confined to `AGENTS.md` and `CHAGELOG.md`; both histories and instructions were retained. On the combined source, the immutable publication and daemon-client Python tests passed 35/35 using `uv run --locked --extra openshell`, and the focused Rust daemon-client test passed 1/1 through `scripts/dev-rust.sh --focused` and the shared build slot. These checks do not replace the live OpenShell and GCS gates below.

The first CI run on that merge stopped at `ruff format --check` because the
merged test fixture needed formatting. After formatting that file, local
`make ci-lint` passed across the repository: Ruff check and format passed,
and BasedPyright reported 0 errors and 1,031 warnings. The current head still
needs its own hosted check result.

## Integration gates

Python `_snapshot` selects the create-only method when the trusted default backend is an admitted `OpenShellSandbox`. If a CompositeBackend route captures the specific artifact path, publication returns `unsupported` and materialization fails; it cannot fall back to generic upload. Route matching checks both an exact route root and the slash-delimited prefix, matching Deep Agents' CompositeBackend semantics. The SaaS HTTP daemon remains on its existing generic upload path to avoid an immediate artifact outage, so its partial-final risk is unresolved. Cloud Storage FUSE does not support hard links and does not promise POSIX atomic rename ([overview](https://docs.cloud.google.com/storage/docs/cloud-storage-fuse/overview)). The silo needs an authorized native Cloud Storage create with `ifGenerationMatch=0`, mapped from trusted provisioner bucket/object metadata, then a read/hash on HTTP 412 to distinguish identical retry from conflict ([preconditions](https://docs.cloud.google.com/storage/docs/request-preconditions)). A generic-upload fallback must never be used for the admitted OpenShell route.

The Rust Quantum daemon client now has a typed `put_immutable` response, exact-path echo validation, and the admitted session route. Its focused shared-slot test passed 1/1 locally; `cargo fmt --check` passed after formatting. Draft [PR #1399](https://github.com/BitterSecurity/Decepticon/pull/1399) now stacks on this branch and connects the Rust artifact publisher to the contract; it has separate local verification and remains unmerged.

The OpenShell workload filesystem and admission path need live verification of `O_TMPFILE`, `linkat(AT_EMPTY_PATH)`, create-only results and scope. No live OpenShell or GCS silo was available locally. Do not close #1396 or mark the PR ready until both production paths and Rust integration are verified. The current shared-UID process model also needs a deployment review of `/proc` access to daemon file descriptors and parent-directory ownership before making an adversarial immutability claim.

## Existing snapshots and recovery

An existing complete snapshot with identical bytes is accepted without rewriting it. A different existing file remains a conflict. Snapshots written before this protocol have no preparation marker, so a legacy partial write cannot be distinguished safely from later tampering using the file alone. This change does not silently replace either one. Recovery of a legacy conflict requires an operator to compare the checkpoint's committed revision and available audit evidence, then repair the affected file under a separate audited procedure. No automatic migration or repair is claimed.
