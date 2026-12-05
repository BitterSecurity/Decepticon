# Rust sandbox web learning store verification

Source baseline: Decepticon OSS `6b15092d`,
`packages/decepticon/decepticon_sandbox/web/learning.py`. The new Rust module
is `runtime/sandbox-web/src/learning.rs` and stays outside the active sandbox
image. This PR is a proposed library port, with no release or Python removal.

The Python CLI starts a fresh process for each web request. Two Rust shapes were
considered. Free functions could pass a path through every call. A
`LearningStore` owns that path and the TTL and entry limits, while each method
reloads the JSON file. The latter keeps the per-call file behavior and gives
future sandbox callers one configuration point. The store accepts a path from
its caller; it does not verify the engagement workspace. That check belongs to
the Rust command entry point when it is ported.

With Python's clock fixed at `2026-12-05T00:00:00+00:00`, direct source calls
recorded these cases:

| Case | Python result | Rust check |
| --- | --- | --- |
| URL `https://User:Pass@Example.COM:443/path?x=1`, mobile | `user:pass@example.com:443::mobile` | `python_recorded_keys_and_failure_classes` |
| Same route recorded twice | `wins=2`, `consecutive_fails=0` | `python_recorded_wins_and_failure_strikes` |
| Transient failure, then two real blocks | `0`, `1`, then entry removed | `python_recorded_wins_and_failure_strikes` |
| 31-day-old entry, invalid timestamp and two recent entries with cap 2 | `unknown::desktop`, `today::desktop` retained | `python_recorded_ttl_and_lru` |
| Timestamp with 123000 microseconds | `2026-12-05T00:00:00.123000+00:00` | `timestamp_keeps_python_microsecond_width` |

The Rust store accepts the Python JSON format. It writes sorted keys through
a unique temporary file and replaces the destination. Like the Python source,
a corrupt or unreadable file reads as an empty store and a failed write does
not fail the fetch. Concurrent process writes can still lose one update; the
active Python store has the same limitation.

Local gate on 2026-12-05:

- `cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --check` passed.
- `bash /home/catow/.local/bin/with-build-slot cargo +1.100 test --locked --offline --manifest-path runtime/sandbox-web/Cargo.toml --all-targets` passed: 31 library tests and five learning integration tests.
- `bash /home/catow/.local/bin/with-build-slot cargo +1.100 clippy --locked --offline --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings` passed.
- `git diff --check` passed.

These checks cover the library and source-recorded behavior. The sandbox image
still uses Python learning and Python fetch execution. Rust transport, fetch
chain, browser fallback and the CLI envelope must be ported and tested before
the image can switch to the Rust binary.
