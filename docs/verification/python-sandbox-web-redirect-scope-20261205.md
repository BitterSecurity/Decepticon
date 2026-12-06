# Public web boundary and Python redirect verification

Proposed [PR #1233](https://github.com/BitterSecurity/Decepticon/pull/1233)
builds on merged [#1232](https://github.com/BitterSecurity/Decepticon/pull/1232).
This work has not been released or deployed.

## Behavior under review

`web_search` and `web_fetch` now use a dedicated, policy-verified OpenShell
sandbox with an explicit public IPv4 destination policy on HTTP(S) ports. The
fixed web command issues GET requests; OpenShell does not inspect methods in
the TLS pass-through configuration. The management process submits a fixed
Python command and positional arguments,
with no agent shell and no engagement workspace mount. The web CLI does not load
`plan/roe.json`. The engagement sandbox's `osint_allowance` was removed, leaving
only its RoE destinations. The changed policy hash prevents a previously
admitted engagement sandbox from matching the new binding.

The active Python fetch engine validates every redirect in its pooled
transport. The pre-existing curl probe handled redirects manually, but root
warmup and Phase 0 HTTP used curl's automatic redirects and could follow a hop
without an SSRF or optional scope check. Warmup, Phase 0 HTTP, probe and grid
now pass through the guarded transport. A blocked redirect produces a safety
refusal, and the tool withholds retry advice. The optional scope predicate is
retained for other callers, but the public web CLI passes `None` for ordinary
search and fetch.

In the dedicated web session, URL classification resolves hostnames through a
fixed DNS-over-HTTPS resolver before the managed-session bypass. Hostless
OpenShell endpoints are ineligible for policy DNS in v0.1.11, so an exact
resolver endpoint is part of the policy. The classifier rejects private,
loopback, link-local, metadata, malformed and unresolved destinations,
including synthetic `198.18.0.0/15` answers. This check runs for each redirect
hop. The checked IPv4 address is
bound to curl with `CurlOpt.RESOLVE` for that request, and `CurlOpt.PROXY=""`
prevents an environment proxy from bypassing that binding. Public web sessions
do not run Playwright or yt-dlp: their internal requests and redirects cannot
currently be checked before connecting, and OpenShell does not restrict local
loopback inside a sandbox.

## Local evidence

On Python 3.13 with curl_cffi 0.15.0, the local loopback regression server
returned `/start` to `/outside`. The pre-fix source at `4e477330` sent both
requests in warmup and Phase 0. With the guarded transport, both paths sent
only `/start` when the predicate refused the next hop. A direct pooled request
also refused before the second request; a request without a scope predicate
followed an otherwise safe redirect. The fetch-chain and tool tests check trace
refusals, grid fall-through, and suppressed retry guidance.

The affected command, run from the repository root:

```bash
uv run --locked --extra openshell --with curl-cffi==0.15.0 pytest \
  packages/decepticon/tests/unit/backends/test_openshell_web.py \
  packages/decepticon/tests/unit/backends/test_openshell_local.py \
  packages/decepticon/tests/unit/middleware/test_policy_compiler.py \
  packages/decepticon/tests/unit/sandbox_web \
  packages/decepticon/tests/unit/tools/web/test_search.py -q
```

Result: **210 passed**, three existing import deprecation warnings, no skips.
Tests cover the explicit public CIDR complement, policy conversion through the
actual OpenShell SDK 0.1.11, fixed argument vector, sandbox identity checks,
absence of RoE loading, private/metadata URL refusal, four live-resolved
loopback aliases, private and mixed DNS answers, malformed/unresolved
destinations, synthetic DNS refusal, the fixed DoH query, and the redirect cases.
New transport tests
cover DNS pinning on each redirect and root warmup, one-shot requests, IDNA
host normalization, proxy suppression, the five HTTP Phase 0 routes, and
browser/yt-dlp refusal in public web sessions.

Before the pinning fix, an independent local HTTP server received a request
when Python's DNS preflight was mocked to a public address but curl resolved the
same hostname to loopback. With `CurlOpt.RESOLVE`, the server received no
request; a local fake environment proxy also received no request after
`CurlOpt.PROXY=""`. These checks exercised curl_cffi 0.15.0 directly outside
OpenShell. A separate curl_cffi probe showed that a Unicode URL hostname needs
the IDNA form in `CurlOpt.RESOLVE`; the public-web classifier now supplies it.
Using the managed public-web markers outside OpenShell, a real DoH lookup for
`example.com` returned two public IPv4 addresses and the pinned curl_cffi
request returned HTTP 200 with 577 response bytes. This proves the app-side
resolver and HTTP path, not OpenShell admission.
The sandbox web CLI also returned ten DuckDuckGo hits for `Rust programming
language` with a two-attempt budget. A two-attempt `web_fetch` of
`https://www.rust-lang.org/` succeeded after one trace attempt, ended at
`https://rust-lang.org/`, and returned 18,453 content characters with a
`weak_ok` verdict. Both commands used the managed public-web markers outside
OpenShell, so they verify the application path and real external services but
not the sandbox network policy.
Ruff check and format check passed for the changed Python files;
`git diff --check` passed.

The generated v0.1.11 policy passed the official CLI's offline `policy lint`.
The v0.1.11 gateway binary accepted the Docker TOML with `config preflight`.
These are parser/config checks; offline lint also accepts an overly broad
`0.0.0.0/0` endpoint, so the test independently checks that no emitted CIDR
overlaps any excluded range. The official v0.1.11 Python SDK accepted the
hostless public IPv4 and exact DoH endpoints in TLS pass-through mode.

The earlier PR-stage checks passed 91 sandbox web tests, 11 web tool tests,
identical regenerated Phase 0 fixture, and Ruff check/format. The current
broader command supersedes the earlier test totals; the fixture was not changed
by the public web boundary edit.

## CI failure corrections, 2026-12-06

After the PR was retargeted from its merged stack base to `main`, reopening it
started the first hosted CI run for this head. The Python lane exposed four
repository-wide Ruff errors in the Rust comparison fixture generators and two
type errors in this PR's tests. The audit lane reported 30 advisories for the
locked `filelock` 4.2.4, all fixed by the available 4.3.0 release. The lock now
resolves 4.3.3.

Locally, `make ci-lint` passed with zero basedpyright errors, `uv lock --check`
passed, and `pip-audit --disable-pip --no-deps` over every locked registry
package reported no known vulnerabilities. The formatted Phase 0 and fetch-tier
generators produced byte-identical existing fixtures; the reporting generator
rewrote its fixture with no Git diff. The scheduler generator now accepts the
transport's `scope_check` argument. Its one `ssrf_redirect` case records the
new Python refusal stop reason and suppressed browser hints, whereas the
checked-in Rust comparison fixture still describes the earlier behavior. That
Rust parity update remains open before the Rust web command cutover.

The next hosted CI run passed the audit, lint, typing, Compose, and sandbox
Docker build lanes. Its Python lane stopped at `check-skill-graph`: the
checked-in Skillogy Cypher dump still contained the previous open-web skill
body. Regenerating the dump changed one `open-web` node line; local
`make check-skill-graph` now passes with 2,140 nodes and 5,763 edges.

The following hosted Python lane passed lint, typing and the graph check, then
failed 12 tests because CI's default virtual environment omitted the
sandbox-only `curl_cffi` transport. The root development dependency group now
pins 0.15.0, matching the sandbox image while keeping it out of the management
application's production dependencies. The equivalent explicit
`uv run --with curl-cffi==0.15.0 --extra mcp` invocation passed the 21 redirect
and public-web transport tests locally. A Makefile-only correction also
triggered the unrelated telemetry audit lane, which found a pre-existing `ws`
advisory; the final correction leaves the Makefile test targets unchanged.
With the development dependency in the lock, `uv sync --dev --locked` followed
by the CI-style `uv run --extra mcp pytest` command passed the same 21 tests.

## Limits

No live OpenShell gateway or admitted sandbox was available for this work, so
kernel egress and a public-page fetch inside OpenShell are not claimed. A full
Docker image build was deferred while the shared machine's C: drive had limited
free space.
`docker compose config --quiet` also requires the repository's absent local
`.env` file. A temporary empty file was created for the check and removed
afterward; `OPENSHELL_GATEWAY_TAG=0.1.11 docker compose --profile openshell
config --quiet` exited zero. The policy supports public IPv4 on ports 80/443
only. JavaScript-only pages and YouTube metadata may be unavailable without
browser or yt-dlp fallback. Live admission is still needed to prove the HTTP
path uses the intended OpenShell egress boundary.
[ADR-0020](../adr/0020-public-web-openshell-boundary.md)
describes the intended boundary and remaining compatibility limits.
