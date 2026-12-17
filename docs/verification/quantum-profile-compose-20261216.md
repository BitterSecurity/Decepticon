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
- The first local Rust attempt returned exit 75 before compilation because
  Windows C: had 2.8 GiB free, below the shared slot's 5 GiB floor. After
  space recovered, `scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime role_models::tests` compiled and passed 10
  role-model tests, including forced-model advertised-route rejection. A
  subsequent focused `check -p decepticon-quantum-runtime` returned exit 75
  before compilation when C: fell to 4.9 GiB; WSL had 750.9 GiB free. The
  regression test was committed before the fix but could not run in the red
  state, so there is no local failing/passing pair. No direct Cargo bypass was
  used. Hosted run 49932416016 passed Rust all-target check/test/Clippy at
  code head `b45039f2`; hosted evidence does not prove the live proxy route.
- A provider-backed CLI/TUI run and full Quantum image build remain required
  before #1262 can close. The default Python service is unchanged.

## Current proxy boundary

[PR #1614](https://github.com/BitterSecurity/Decepticon/pull/1614) now generates
the LiteLLM runtime route list from configured providers. Its exact-head
hosted container returned authenticated `/v1/models` HTTP 200 with only
`ollama_chat/qwen2.5:0.5b` when Ollama was the only configured provider. This
Quantum change tests that same route set with the default priority and no
provider credentials in the Quantum environment. The Quantum Compose override
now forwards forced and desktop model names alongside the existing Quantum
model value; a rendered Compose configuration confirmed all three values.
Local focused Rust testing was deferred before compilation by the shared build
slot: Windows C: 2.0 GiB free, 5 GiB required. The PR's hosted integration job
starts the real LiteLLM proxy and tests Rust's authenticated route selection;
its exact-head result is recorded in the PR. A listed route signals proxy
registration; it does not validate expiring upstream auth or run inference.
