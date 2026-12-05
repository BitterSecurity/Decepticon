# Rust sandbox web transport adapter verification

This unit connects the standalone curl scheduler to the existing Rust session
pool. It is intended for the admitted OpenShell `/execute` path and does not
switch the active Python command.

## Shape decision

Two shapes were traced before implementation:

1. A second HTTP loop inside the scheduler would own browser-profile clients,
   redirects, scope checks, cookies and request counts beside `SessionPool`.
2. A thin private `GridClient` adapter borrows `SessionPool`, `SafetyPolicy` and
   the RoE predicate. A public runner gives that same predicate to the
   scheduler and pool; the pool owns sessions and the scheduler owns attempts.

Shape 2 has one owner for each state. The transport response carries lossy
UTF-8 text, the response body bytes and parsed Set-Cookie name/value pairs, so
the adapter can supply the validator and WAF detector without reconstructing
bytes from text. Refused RoE and SSRF redirects have distinct transport errors
and scheduler prefixes; neither kind is eligible for browser retry. The
`Sync` RoE predicate bound lets the borrowed policy remain safe across the
boxed `Send` request future. The source Python implementation passes a root
URL to its pool warmup; this Rust pool receives the original deep URL and
computes the root internally, as verified by the scheduler contract test.

## Source and behavior boundary

Python `fetch_chain._run_attempt` reads `response.content`, `response.text`,
headers, cookies and the final response URL. Its pool manually checks each
HTTP redirect against SSRF policy; RoE is enforced by the outer scope gate and
the admitted sandbox. The Rust adapter maps those response fields from the
existing `SessionPool`, with byte length kept separate from decoded text, and
supplies the same RoE predicate to both scheduler and pool. The Rust transport
also checks RoE on every redirect. This is a deliberate stronger refusal
inside the admitted OpenShell `/execute` route. A refusal does not retry in a
browser.

Python's exhausted SSRF-redirect case skips its local browser fallback but
still returns `needs_agent_browser=true` and an agent-browser suggestion. Rust
suppresses both fields when the trace contains a recognized RoE or SSRF
transport refusal. The checked-in Python fixture remains unmodified; its
Rust comparison adjusts only that one SSRF case to record this intentional
safety correction. Ordinary 429 and other failure results retain their Python
comparison. The shared safety-refusal predicate also suppresses the R7
`browser_navigate` summary hint when three WAF challenges precede a refused
RoE or SSRF hop. An ordinary three-challenge result retains that hint.

`wreq` is configured without its charset feature, so the transport keeps its
existing lossy UTF-8 text decoding while preserving raw response body bytes.
This is not a byte-for-byte promise for non-UTF-8 pages decoded by Python
`curl_cffi`. The adapter always uses the supplied pool; the active Python
`INSANE_NO_SESSION_POOL` switch has not been wired into a Rust command.

## Local verification

Run on 2026-12-05 with Rust 1.100 and the shared build slot, reusing the
existing task target directory:

- The new local HTTP integration suite passed 3/3 cases. It exercised one root
  warmup and probe on the same session, a warmup cookie on the probe, final URL
  and request counts, a one-byte invalid UTF-8 body with parsed Set-Cookie WAF
  detection, and separate RoE/SSRF redirect refusals before a second request
  or browser eligibility, including result-level browser guidance.
- After correcting the result-level safety guidance and R7 summary, the
  focused scheduler and pooled adapter suites passed 6/6 tests. The
  Python-generated SSRF case records the source's browser hint before the
  documented Rust safety correction; all other source cases remain exact. A new
  case checks three WAF challenges followed by either an SSRF or RoE refusal.
- The full standalone crate passed 64/64 all-targets tests. All-targets Clippy
  passed with `-D warnings`; Rust format and Git whitespace checks passed.

The first focused run failed one test because its SSRF case used an RoE
predicate that refused `file:` first. That case now omits RoE so each safety
boundary is tested separately, and the complete focused suite passed. Only
local loopback HTTP was exercised. The active Python web command, live WAF,
Playwright, Phase 0, full Docker image and public Quantum package build were
not exercised by this unit.

## Latest-main acceptance, 2026-12-06

The four PR commits were replayed onto merged `main` at
`f72421fd5653e8b48e73a6e6e8c38a9d5a6378fe`. The implementation patch
under `runtime/sandbox-web/src` and `runtime/sandbox-web/tests` remained
byte-identical after removing Git's blob-index lines from the diff (SHA-256
`cb0d51adb2b103c566cd127c0f1fee057a11f928bdbef6dd870b2d510bafb348`).
Only the shared changelog status changes on the new base. The live Python
command and external network remain outside this acceptance run.
An independent review of the rebased source passed. It confirmed that the
merged cookie API change does not affect the adapter and that a future
general `web_fetch` call can omit the optional engagement-scope predicate.
The active command and OpenShell policy must still make that separation when
they are connected.
Shared-slot Rust 1.100 all-target tests passed 64/64 on this latest base,
including the local loopback adapter cases. Shared-slot all-target Clippy
passed with `-D warnings`; Rust formatting and `git diff --check` passed.
