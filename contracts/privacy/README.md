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
| version | DECEPTICON_VERSION (metadata only; never grants consent) |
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
The saved mode reader accepts at most 64 bytes from a regular, non-symlink file;
FIFO and linked files do not supply consent. Explicit environment consent is
still governed by the refusal and benchmark precedence above.

`opt-out-markers.json` is a separate cross-language contract for the persistent
refusal marker. Only a definite missing marker means no refusal. A dangling
symlink, directory or nonregular settings parent must suppress telemetry and the
launcher's reconsent prompt without creating an identity. The symlink case is
exercised where the platform permits it. The reader never follows marker
links. An explicit local re-enable may remove the marker entry itself; it
must not change the link target. A linked settings directory remains off and
explicit preference writes reject it without changing the target directory.

On POSIX the Python and Rust product readers open the configured home, then
open `telemetry` relative to that held home directory without following a
`telemetry` link. The marker, saved mode, install ID and finding secret are
resolved relative to one held `telemetry` directory. Python's explicit mode
and marker writers use the same directory operation boundary. A configured
`DECEPTICON_HOME` symlink remains valid; its target is fixed when the home is
opened. An ancestor replaced before that open can select another home.
Separate synthetic rename tests replace the `telemetry` pathname after open:
the prior refusal stays effective and no identity is written to the replacement
directory. With saved consent and no refusal, new files stay in the original
opened directory. Consent is a snapshot at the marker lookup. Creating a
marker in that same opened directory immediately after the lookup cannot
revoke the resolution already in progress, and an already running sender does
not stop immediately when consent changes.

The Go launcher checks its marker through a held directory on Linux and macOS
before its reconsent prompt. Windows launcher and product readers use static
path and link checks. Their concurrent pathname replacement behavior has not
been verified; track that boundary separately from the POSIX reader tests.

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
