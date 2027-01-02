# Review and verification

[Layout index](README.md)

## Before changing ownership

Record the base commit and the exact proposed revision. Check pending changes to the same files, including manifests, imports, distributions and test fixtures. Identify readers outside the repository. If external usage is unknown, keep existing package names and data paths available. Split an internal extraction from a public rename or data conversion.

## Evidence by change

| Concern | Evidence required |
| --- | --- |
| Cargo membership | Compare the owner of each tracked manifest, lockfile and binary using the [workspace tests](../../../tests/qualification/test_workspace.py). Report which roots actually ran. |
| Offline files | Test the source and candidate independently. Compare the V1 manifest, file bytes, modes and modification times. Exercise both directions, interrupted operations, invalid inputs and existing destinations with [the parity suite](../../../tests/ci/verify_workspace_backup_rust.py). |
| Drafts | Read an old file, retain Unicode, save and reopen, preserve unparseable bytes, and check private permissions on supported platforms. Test editing separately from on-disk encoding. |
| Privacy | Run both language readers against [the same cases](../../../contracts/privacy/README.md). Disabled consent must not create identity files. |
| Settings | Run the [environment fixtures](../../../contracts/settings/README.md) in each client. Expected differences are part of the contract. |
| Version display | Check an unstamped package, an explicit release, a development version and a standalone client. Check [source parity](../../../tests/test_dev_version_sources.py) separately. |
| External compatibility | Record the tested consumer release and format version, the evidence and the scope of support. Treat untested combinations as unknown. |

## Evidence quality

Use disposable directories and synthetic data. Record passing, failing, skipped and untested checks separately. Persist reviewer-facing results with the change. A module test does not verify an installed product. A container containing an isolated utility verifies only that utility. Independent review, required checks, merge and post-merge verification are separate milestones. Do not mark a change shipped based on a local branch or an open pull request.

## Handoff

Leave the base and candidate revisions, files changed, compatibility decisions, failures observed on the unmodified base, last successful test and next unverified assumption in the handoff. Re-read the actual branch and pending reviews before continuing. Keep local logs and session-specific notes outside the public tree.
