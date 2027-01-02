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
| Model catalog | Check all four [generated files](../../../model-catalog/README.md) for drift. Check the two embedded role catalogs separately. Record which older readers were tested. |
| Settings | Run the [environment fixtures](../../../contracts/settings/README.md) in each client. Compare each result with its own expected map. |
| Version display | Check an unstamped package, an explicit release, a development version and a standalone client. Check [source parity](../../../tests/test_dev_version_sources.py) separately. |
| External compatibility | Record the tested consumer release and format version, the evidence and the scope of support. Treat untested combinations as unknown. |

## Offline export compatibility

Use the [workspace V1 example](../../../contracts/backup/README.md) as a fixed
reference when checking the two current writers. Equality between the two
writers alone would miss a change shared by both. Check a released reader
in isolation and record its source revision. The v3.0.0 Python reader and
the current Python reader may be identical. Count distinct implementations
separately from the number of releases tested.

## Local settings compatibility

The [Go reader](../../../clients/launcher/internal/config/environment.go) returns
file entries and discards partial results on read errors. The [TUI reader](../../../clients/tui/src/settings/environment.ts)
uses Node's parser and overlays process values, including empty strings. If
the file cannot be read, the TUI uses the process environment alone.

Preserve the separate expectations for unquoted hashes, trailing comments,
`export` prefixes and escaped newlines in double quotes. The shared fixtures
cover synthetic file contents. Check file errors separately and limit test
output to synthetic keys. Shell and Compose expansion are outside this contract.

## Evidence quality

Use disposable directories and synthetic data. Record passing, failing, skipped and untested checks separately. Persist reviewer-facing results with the change. A module test does not verify an installed product. A container containing an isolated utility verifies only that utility. Independent review, required checks, merge and post-merge verification are separate milestones. Do not mark a change shipped based on a local branch or an open pull request.

## Handoff

Leave the base and candidate revisions, files changed, compatibility decisions, failures observed on the unmodified base, last successful test and next unverified assumption in the handoff. Re-read the actual branch and pending reviews before continuing. Keep local logs and session-specific notes outside the public tree.
