# Telemetry consent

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
When disabled, configuration must leave no installation ID or local secret
on disk and return the nil ID and no secret. The positive controls use a
reserved invalid domain. These cases do not cover the setup wizard.
