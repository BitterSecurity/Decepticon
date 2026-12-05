# Active Python sandbox web redirect scope verification

Proposed PR: [link pending](https://github.com/BitterSecurity/Decepticon/pulls). This branch is stacked on [#1232](https://github.com/BitterSecurity/Decepticon/pull/1232); it has not been released or deployed.

## Cause and correction

The active OpenShell `/execute` web engine remains Python. Its curl probe already followed redirects manually for SSRF checks, but did not pass the engagement RoE predicate to that loop. Root warmup and Phase 0 HTTP used `allow_redirects=True`, so curl followed a redirect without either per-hop scope validation or a per-hop SSRF check. The warmup and Phase 0 paths date to 2026-06-25; the later 2026-11-12 manual redirect guard for normal requests was never propagated to them.

The pooled transport now validates the optional RoE predicate and SSRF classifier before each request, including redirect hops. Warmup and Phase 0 HTTP reuse that transport and retain its session and cookies. Probe and grid pass the same predicate. A refused Phase 0, probe or grid hop is recorded in the trace; warmup remains a best-effort boolean with no trace row. The grid may still try other allowed candidates; if no route succeeds, the result suppresses browser and retry advice. The management-side `web_fetch` wrapper also checks trace refusals so an older or incomplete `stop_reason` cannot produce retry advice.

## Reproduction and local checks

On Python 3.13 with curl_cffi 0.15.0, the test-only loopback server returned `/start` → 302 `/outside`, and its scope predicate allowed only `/start`. Before the fix, the committed tests at `4e477330` failed: `SessionPool.warmup()` rejected the new `scope_check` argument (`TypeError`), and Phase 0 `_cffi_get()` did not raise `_PhaseBlocked` after following `/outside`. The independently reproduced pre-fix requests were `['/start', '/outside']` in both paths.

After the fix, both paths request only `['/start']` and refuse `/outside`. A direct pooled request also refuses before the second request; a request without a RoE predicate still follows an otherwise allowed redirect. The source-level fetch-chain test confirms that a refused redirect still allows later in-scope grid candidates, while final browser hints are withheld. A host-tool test confirms that a safety refusal in the trace overrides stale budget retry guidance.

Local results on 2026-12-05:

- `packages/decepticon/tests/unit/sandbox_web`: **91 passed** (Python 3.13, pytest, PyYAML, BeautifulSoup, publicsuffixlist 1.1.2.20261204, curl_cffi 0.15.0, pydantic and pydantic-settings).
- `packages/decepticon/tests/unit/tools/web/test_search.py`: **11 passed** with the required LangChain and Deep Agents import dependencies.
- Regenerated the Phase 0 Python fixture with `PYTHONPATH=packages/decepticon uv run --quiet --no-project --python 3.13 --with publicsuffixlist==1.1.2.20261204 python runtime/sandbox-web/tests/generate_phase0_fixtures.py > /tmp/decepticon-phase0-redirect-generated.json` and compared it with `cmp -s /tmp/decepticon-phase0-redirect-generated.json runtime/sandbox-web/tests/fixtures/phase0.json`: **identical**. Regenerated the reporting fixture: **no Git diff**. This change does not modify a Rust fixture or Rust source, so no Cargo build was started.
- Ruff check: **all checks passed**; Ruff format check: **7 files already formatted**; `git diff --check`: **passed**.

## Limits

These checks used a local loopback HTTP listener and source-level mocks. They did not run a full Docker image or an admitted OpenShell sandbox. `scope_check=None` remains the OSINT behavior: no application RoE predicate, while the SSRF classifier still runs. OpenShell's managed policy is the network authority; `INSANE_ALLOW_PRIVATE=1` was set only inside loopback tests. The classifier checks DNS before curl, but does not pin the address curl later uses. Playwright templates have a separate SSRF route guard and no independent per-navigation RoE check in this patch; yt-dlp remains a separate subprocess path with its existing entry check. This PR does not claim those paths are fully covered by the HTTP redirect fix.
