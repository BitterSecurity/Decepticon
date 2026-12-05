# Public web boundary and Python redirect verification

Proposed [PR #1233](https://github.com/BitterSecurity/Decepticon/pull/1233)
builds on merged [#1232](https://github.com/BitterSecurity/Decepticon/pull/1232).
This work has not been released or deployed.

## Behavior under review

`web_search` and `web_fetch` now use a dedicated, policy-verified OpenShell
sandbox with read-only HTTP(S) access to explicitly listed public IPv4 ranges.
The management process submits a fixed Python command and positional arguments,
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

In the dedicated web session, URL classification resolves hostnames before the
managed-session bypass. It rejects private, loopback, link-local, metadata,
malformed and unresolved destinations. The OpenShell synthetic DNS range
`198.18.0.0/15` is accepted only for a hostname; a direct URL to that range is
refused. This check also runs for each redirect hop.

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

Result: **193 passed**, three existing import deprecation warnings, no skips.
Tests cover the explicit public CIDR complement, policy conversion through the
actual OpenShell SDK 0.1.11, fixed argument vector, sandbox identity checks,
absence of RoE loading, private/metadata URL refusal, four live-resolved
loopback aliases, private and mixed DNS answers, malformed/unresolved destinations,
the synthetic DNS placeholder, and the redirect cases.
Ruff check and format check passed for the changed Python files;
`git diff --check` passed.

The generated v0.1.11 policy passed the official CLI's offline `policy lint`.
The v0.1.11 gateway binary accepted the Docker TOML with `config preflight`.
These are parser/config checks; offline lint also accepts an overly broad
`0.0.0.0/0` endpoint, so the test independently checks that no emitted CIDR
overlaps any excluded range. The official v0.1.11 Python SDK accepted the
hostless policy and returned the expected REST/read-only endpoint fields.

The earlier PR-stage checks passed 91 sandbox web tests, 11 web tool tests,
identical regenerated Phase 0 fixture, and Ruff check/format. The current
broader command supersedes the earlier test totals; the fixture was not changed
by the public web boundary edit.

## Limits

No live OpenShell gateway or admitted sandbox was available for this work, so
kernel egress and a real public-page fetch are not claimed. A full Docker image
build was deferred while the shared machine's C: drive had limited free space.
`docker compose config --quiet` also requires the repository's absent local
`.env` file. A temporary empty file was created for the check and removed
afterward; `OPENSHELL_GATEWAY_TAG=0.1.11 docker compose --profile openshell
config --quiet` exited zero. The policy supports public IPv4
on ports 80/443 only. The browser and yt-dlp tiers retain their own subprocess
paths; live admission is needed to prove every tier uses the intended OpenShell
egress boundary. [ADR-0020](../adr/0020-public-web-openshell-boundary.md)
describes the intended boundary and remaining compatibility limits.
