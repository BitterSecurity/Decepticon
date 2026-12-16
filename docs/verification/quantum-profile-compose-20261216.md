# Quantum role profile startup

Status: proposed for [#1262](https://github.com/BitterSecurity/Decepticon/issues/1262). No OSS release or default runtime cutover.

## Cause and decision

The Quantum Compose preview required `DECEPTICON_QUANTUM_MODEL`, which made the
Rust catalog assign the same model to every role. Compose also removes the
default `.env` file from the Quantum container. Removing the required value
alone would leave the catalog without provider credentials and fail startup.

The Quantum server now queries the running LiteLLM proxy's authenticated
`/v1/models` route list with its existing proxy key. The catalog intersects
that list with the configured profile, priority, dynamic model names and
per-role overrides. A missing alias fails startup or is excluded from the
fallback chain. Forced explicit aliases are checked against the same list in
`litellm` mode; direct mode keeps explicit models without inventory. This
keeps provider keys in LiteLLM. A launcher-published
inventory was rejected because it could disagree with the live proxy after
configuration changes. The proxy route list proves registration, not that an
OAuth credential is still valid; #1404 tracks that live credential boundary.

## Evidence and limits

- Before the change, Compose rendering without `DECEPTICON_QUANTUM_MODEL`
  failed with `required variable DECEPTICON_QUANTUM_MODEL is missing a value`.
- After the change, the same Compose configuration with a disposable empty
  `.env` rendered exit 0. The Quantum service had an empty explicit-model
  value, `litellm` route mode, `eco` profile and empty priority, which selects
  the catalog's default priority. The disposable `.env` was removed.
- At the current branch, Rust compilation and affected tests are pending. The
  shared build slot returned exit 75 before compilation because Windows C:
  had 2.8 GiB free, below its 5 GiB minimum; WSL had 751 GiB free. The
  regression test was committed before the fix but could not be run in either
  state, so there is no local failing/passing runtime result. No direct Cargo
  bypass was used.
- A provider-backed CLI/TUI run and full Quantum image build remain required
  before #1262 can close. The default Python service is unchanged.
