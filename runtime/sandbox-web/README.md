# Sandbox web policy core (Rust)

This standalone crate ports the public fetch and search command from
`decepticon_sandbox.web`. The Quantum Agent path invokes its
`decepticon-sandbox-web` binary inside OpenShell. It uses the session pool,
bundled WAF profiles, and guarded Phase 0 and curl routes. The OSS application
remains local-only.

| Module | Responsibility |
| --- | --- |
| `url_transforms` | Ordered desktop/mobile URL variants and de-duplication |
| `safety` | URL, DNS, SSRF and redirect policy, including OpenShell-managed mode |
| `waf_detector` | Generic WAF signal matching against the bundled YAML catalog |
| `providers` | Closed DuckDuckGo search provider and HTML result parsing |
| `validators` | Status, challenge, JSON, selector and content-size verdicts |
| `learning` | Per-host route history, expiry, failure strikes and bounded JSON storage |
| `transport` | Browser-profile HTTP GET with manual, checked redirects |
| `session_pool` | Per-host/profile client reuse, root warmup, browser cookie bridge and request statistics |
| `reporting` | Typed fetch progress, success/failure result projection, route diagnostics and R7 hints |
| `planner` | Deterministic diversity grid, top-three profile interleave, probe exclusion and learned-route promotion |
| `scheduler` | Probe-first curl grid execution, RoE gates, validation, budgets and typed progress through an async client callback |
| `pooled_grid` | Session-pool curl adapter and shared Phase 0 then grid entry point used by the admitted OpenShell command |
| `phase0` | Six official public-endpoint route decisions with per-target RoE and SSRF gates and async HTTP/yt-dlp callbacks |
| `pooled_phase0` | Session-pool HTTP adapter with checked redirects and yt-dlp execution gated by the managed-session marker and disabled in public-web sessions; the caller supplies actual OpenShell policy |
| `yt_dlp` | Fixed-argument subprocess output, timeout and error translation for the Phase 0 media route |
| `fetch_tiers` | Entry RoE gate, Phase 0 first routing, and curl probe/grid fall-through with one ordered result trace |
| `fetch_envelope` | Fetch result JSON, Unicode-aware inline limit, optional complete-body scratch file and exit status |
| `search_envelope` | Provider gate before fetch, provider-only request marker, parsed search JSON and exit status |
| `executor` | Runs the Playwright templates through Node, checks the browser's final URL and scope, and bridges its cookies to the session pool; tested library code that no command calls yet |
| `bias_check` | No-Site-Name scan of the Python web engine, as the `bias_check` binary |
| `main` | Typed `fetch`/`search` command parsing and guarded pooled execution |

The command accepts common options after the subcommand, like the Python CLI:

```sh
cargo +1.100 run --locked --manifest-path runtime/sandbox-web/Cargo.toml -- fetch https://example.com --json
cargo +1.100 run --locked --manifest-path runtime/sandbox-web/Cargo.toml -- search 'rust security' --provider duckduckgo --json
```

In an OpenShell managed session, `DECEPTICON_MANAGED_SESSION=1` requires
`DECEPTICON_OPEN_WEB_SESSION=1`; an engagement session is refused before any
request. Unmanaged invocations retain the existing address policy. Public web
search and fetch do not load engagement RoE. Search rejects an unlisted provider
before calling the fetch path. The CLI bounds `--timeout` to 1–300 seconds and
`--max-attempts` to 1–1000; values outside these limits are parser errors.
`--no-playwright` and `--json` remain accepted for argument compatibility, but
the Rust command always emits JSON and has no browser fallback. `--no-phase0`
skips the optional Phase 0 HTTP routes. Fetch and search share the per-host
route-learning store. With `--workspace` or `DECEPTICON_WORKSPACE_PATH`, the
store is `<workspace>/.scratch/web_learned.json`. `INSANE_LEARNED_PATH` can
select an explicit path; `INSANE_LEARN=0`, `false`, or `no` disables learning.
Without a workspace or explicit path, learning stays off so a standalone run
does not write to an unowned home directory. The stored route is retried as
the probe and promoted in the grid only when its TLS identity, URL transform,
and referer strategy are recognized. A successful curl route is saved; each
real blocked failure adds one strike, and the second strike evicts the route.

From the repository root, with Rust 1.100 installed:

```sh
cargo +1.100 test --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets
cargo +1.100 clippy --locked --manifest-path runtime/sandbox-web/Cargo.toml --all-targets -- -D warnings
cargo +1.100 fmt --manifest-path runtime/sandbox-web/Cargo.toml --check
```

The sandbox Dockerfile builds and installs this Rust command. The Quantum Agent
OpenShell path executes it with a fixed argv and a dedicated public-web policy.
The default Compose agent remains Python until the Rust runtime cutover.
Wiring the browser fallback into `fetch` and a live test of the final sandbox image remain before
claiming Python web behavior is fully replaced. The temporary-image OpenShell
smoke test is recorded in
[the public-web verification note](../../docs/verification/rust-public-web-isolation-20261206.md).
The Rust transport checks
the supplied scope predicate and address policy before every redirect target.
Its HTTP client disables automatic redirects. With the default unmanaged
configuration, the client also rejects private address literals, filters
private and reserved DNS answers at connection time, and disables system
proxies. OpenShell remains the network authority for managed sessions.
Host tools must keep using the approved OpenShell sandbox route. The learning
store loads the file on each operation, matching the Python subprocess
lifecycle. The caller must supply a path inside its approved
workspace. See the [policy core verification](../../docs/verification/rust-sandbox-web-core-20261205.md),
the [learning store verification](../../docs/verification/rust-sandbox-web-learning-20261205.md),
the [transport verification](../../docs/verification/rust-sandbox-web-transport-20261205.md),
and the [session pool verification](../../docs/verification/rust-sandbox-web-session-pool-20261205.md).
The session pool reuses one browser-profile client per host, warms a deep URL's
root once, and accepts cookies and User-Agent from a browser response.
The browser envelope carries each cookie's original path, Secure flag and
host-only scope for the session-pool bridge.
The reporting module is a pure boundary with no network calls. Its source-derived
fixtures and [verification](../../docs/verification/rust-sandbox-web-reporting-20261205.md)
cover the Python `FetchResult.to_dict()` schema, including Unicode code-point
content length, and the failure escalation hints. The Rust curl scheduler uses
these helpers for its result projection.

The [planner verification](../../docs/verification/rust-sandbox-web-plan-20261205.md)
compares fixed Python output for desktop and mobile routing, avoidance,
duplicate URLs, priority, and unknown profiles. The planner only produces
candidate routes; it does not execute requests or change the active Python
fetch chain.

The [scheduler verification](../../docs/verification/rust-sandbox-web-scheduler-20261205.md)
compares mock-network Python `_fetch_core` cases with Phase 0 and Playwright
disabled. `GridClient` is the async network boundary. The
[pooled adapter verification](../../docs/verification/rust-sandbox-web-transport-adapter-20261205.md)
covers its `SessionPool` implementation with local HTTP, cookie reuse, raw
response bytes and rejected redirect targets. The scheduler returns
`GridOutcome` with reusable `ReportProgress` for later fallback integration.
It is not wired into the active Python command or browser fallback. The
[Phase 0 verification](../../docs/verification/rust-sandbox-web-phase0-20261205.md)
compares the six platform routers with Python source cases. Its callbacks have
an HTTP implementation through `PooledPhase0Client`, covered by the
[Phase 0 HTTP verification](../../docs/verification/rust-sandbox-web-phase0-http-20261205.md).
That adapter checks HTTP redirect hops through `SessionPool`. The yt-dlp
subprocess uses fixed arguments and runs only when the managed-session marker
is present and the public-web marker is absent. OpenShell policy must enforce
its network destinations because yt-dlp follows redirects internally. The Rust process adapter and its limits
are recorded in [local verification](../../docs/verification/rust-sandbox-web-ytdlp-20261205.md).
The [fetch-tier verification](../../docs/verification/rust-sandbox-web-fetch-tiers-20261205.md)
compares Python `_fetch_core` with Phase 0 enabled and Playwright disabled.
`run_phase0_then_grid` keeps a Phase 0 success terminal and returns the typed
`GridOutcome` on fall-through so a future browser wrapper can continue it.
Its injected clients do not make requests without a caller-supplied adapter.
`run_pooled_fetch_tiers` supplies both HTTP clients from one `SessionPool` and
one RoE predicate. Its [local verification](../../docs/verification/rust-sandbox-web-pooled-tiers-20261205.md)
covers the grid path and an entry refusal. The active `/execute` command still
uses Python, and browser fallback remains separate.
The [search envelope verification](../../docs/verification/rust-sandbox-web-search-envelope-20261205.md)
records the provider gate and JSON contract. The standalone CLI connects that
callback to the guarded session pool; see the [CLI verification](../../docs/verification/rust-sandbox-web-cli-20261206.md).
