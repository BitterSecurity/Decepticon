# Privacy examples

## Telemetry consent

Python and Rust read the same synthetic cases in `consent.json`. Each case
uses an isolated home. Missing fields are absent settings. The fixtures
describe configuration only and must never start a sender.

| Input | Setting |
| --- | --- |
| choice | DECEPTICON_TELEMETRY |
| endpoint | DECEPTICON_TELEMETRY_ENDPOINT |
| dnt | DO_NOT_TRACK |
| benchmark | BENCHMARK_MODE |
| saved | Contents of telemetry/mode |
| opt_out | Presence of telemetry/opt_out |

`mode` is the effective choice. `enabled` also requires a nonblank endpoint.
When disabled, the reader returns the nil ID and no secret. It must never
create or modify identity files in this state. Files from a previous opt-in
remain intact.

A saved mode with invalid UTF-8 provides no consent. Both readers preserve
the original bytes and honor explicit settings. Separate tests cover these
bytes because JSON strings cannot represent malformed UTF-8. The positive
controls use a reserved invalid domain. These cases exclude the setup wizard.

## Private files in package archives

[package-files.json](package-files.json) lists synthetic directory and file
names shared by the [npm test](../../clients/tui/src/utils/packagePrivacy.test.ts)
and [Python test](../../tests/qualification/package_privacy.py). Use one name
per entry. Place a marker directly inside each directory and again one level
deeper. Check each filename in the package root and in the source trees.
The npm test also checks the output directory.

Both tests use isolated directories, copied package metadata and synthetic
files. The Python test opens wheels and source archives. The npm test inspects
an offline dry run. Neither test checks the contents of a published package.
