# Review and verification

[Layout index](README.md)

## Before changing ownership

Record the base commit and the exact proposed revision. Check pending changes to the same files, including manifests, imports, distributions and test fixtures. Identify readers outside the repository. If external usage is unknown, keep existing package names and data paths available. Split an internal extraction from a public rename or data conversion.

The [layout map check](../../../tests/qualification/test_repository_layout.py) runs on pull requests that touch mapped areas. It verifies the listed current paths against that revision and parses proposed entries separately. It does not inventory every file or prove that a directory move preserves behavior. Update the map when a listed path moves, then run the affected consumer and compatibility checks below.

## Evidence by change

| Concern | Evidence required |
| --- | --- |
| Cargo membership | Compare the owner of each tracked manifest, lockfile and binary using the [workspace tests](../../../tests/qualification/test_workspace.py). Report which roots actually ran. |
| Offline files | Test the source and candidate independently. Compare the V1 manifest, file bytes, modes and modification times. Exercise both directions, interrupted operations, invalid inputs and existing destinations with [the parity suite](../../../tests/ci/verify_workspace_backup_rust.py). |
| Drafts | Read an old file, retain Unicode, save and reopen, preserve unparseable bytes, and check private permissions on supported platforms. Test editing separately from on-disk encoding. |
| Privacy | Run both language readers and the Go reconsent marker check against [the same cases](../../../contracts/privacy/README.md). Disabled consent must not create identity files. Distinguish absent markers from dangling links or inaccessible paths and reject unbounded/nonregular saved modes. On POSIX, swap the telemetry pathname after opening its directory and check that Python and Rust continue to use the original marker, saved mode and identity location; also exercise Python explicit re-enable and writer paths. On Linux and macOS, check Go's held marker directory too. Report Windows concurrent replacement, a marker added after its lookup and running sender consent limits separately. |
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

## Model data compatibility

Check the two [catalog sources](../../../model-catalog/README.md) separately.
Both releases below used `schema_version: 1` for the catalog. The overlay
is a separate document. A version number alone cannot predict whether
a reader accepts both files.

| Data source | v2.2.2 reader | v3.0.0 reader |
| --- | --- | --- |
| [v2.2.2](https://github.com/BitterSecurity/Decepticon/tree/d839e0ab97f554c7b8ad0b16173def499bd24d5f/model-catalog) | Both accepted | Overlay accepted. Catalog rejected for string costs on 40 of 204 models. |
| [v3.0.0](https://github.com/BitterSecurity/Decepticon/tree/d2623425816afd98e1b57d1af7d80e6bf6562627/model-catalog) | All 220 catalog entries accepted. Overlay rejected for unknown `cli.exclude`. | Both accepted |

These results cover the `Catalog` and `Overlay` validators in each release's
`generate.py`. The current [generator](../../../model-catalog/generate.py)
re-exports the same names from [schema.py](../../../model-catalog/schema.py).
Compare accepted data and validation errors separately before changing a reader.
These checks do not establish client or provider compatibility.
The [offline tests](../../../model-catalog/test_catalog.py) cover an absent
exclusion list and reject string costs. Preserve each original input when
a reader rejects it. Do not silently discard exclusions or coerce prices.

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
