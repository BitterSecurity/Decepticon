# Saved Browser frames for a work — 2026-12-16

Base `origin/main` 2436796bfdc0ad88ceed9f416881605f9c58c4a5, stacked on repeat-run PR #1452 at 549c9227f0c7cd4a0285a563747308ce56acdca9. The instrument architecture is PR #1445.

## Observed boundary

OSS Obscura runs one loopback MCP server and private profile inside the work's OpenShell sandbox. The pinned sandbox image builds Obscura with render support. `browser_screenshot` returns an MCP PNG block; the Python provider writes it under `/workspace/evidence/browser/` and reports path, byte count and SHA-256. The Rust Quantum tool currently reduces that structured result to text and the run event projector discards tool output. SaaS uses a separate live noVNC display identity and companion sandboxes, which cannot be copied into the one-sandbox local work. Upstream MCP docs confirm `browser_screenshot` is a still image, while live screencasting uses CDP: https://github.com/h4ckf0r0day/obscura/blob/main/docs/Use-the-MCP-server.md.

## Shapes

**A — authenticated saved frame (chosen).** Obscura mints a random instance nonce when its server starts and returns it with screenshot metadata. The trusted Rust browser tool emits a typed frame candidate only after a successful structured runner result. The observed-run writer validates the candidate against the same claimed work binding, checks that the provider instance is still current without starting it, reads the exact sandbox file through the admitted daemon, checks path, PNG signature/dimensions, byte limit and SHA-256, and atomically stores frame bytes with a run event. A read-only desktop Browser view reads that immutable event/bytes by work and run identity. The screen labels it a saved capture with time; observation never navigates or grants input.

**B — path-based desktop fetch (rejected).** Render `artifact:` text and let the Tauri host read `/workspace/evidence/browser/` when clicked. A page or tool output could forge a path, the file could change, and the view would have no pinned run or provider instance. It breaks saved evidence semantics.

**C — live noVNC port (deferred).** Requires a display server, viewport and input protocol in the same work sandbox, plus policy-enforced operator control. Obscura's MCP still-image result is not that protocol. Showing a saved capture first gives useful visibility without claiming live control.

## Contract

- `BrowserInstanceId` is generated on Obscura start/restart, retained on healthy reuse, never derived from a pid, timestamp or bearer token. A read-only `observe_instance` local action returns the current healthy ID or unavailable; it never starts a server.
- `BrowserFrameCandidate` carries the work-owned absolute sandbox path, instance ID, claimed byte count and SHA-256 from a successful PNG screenshot only. The Rust tool checks the MIME before emitting it. Treat all candidate fields as untrusted at the Rust boundary. Do not parse free-form tool text or model messages to create a frame.
- The async writer under one `ClaimedWorkRun` checks current admission and provider instance, reads only `evidence/browser/...` through the sandbox daemon, validates PNG signature/IHDR dimensions and bounded bytes, then commits the event and blob in one transaction. Limit frames per run and bytes per frame. A failed candidate becomes an honest status/error and never a displayable frame; it must not accidentally abort unrelated findings unless admission itself fails.
- The saved frame read is scoped to work ID, exact intent and generation, and event sequence. It verifies stored SHA and event metadata. No host URL navigation, raw file path fetch, or desktop-owned browser process.
- Browser panel defaults to the latest run, follows selected run history, and shows saved capture time and offline/unavailable state. It never calls the start or control path. CLI/TUI/MCP can consume the same event and detail API later.

## Verification

Python provider tests for new/reused/restarted instance ID and screenshot metadata; Rust tests for candidate validation, cross-work/run denial, byte/hash/path/dimension rejection, atomic event/blob, repeated frame limit; stdio/Tauri/TS contract checks; rendered desktop Browser capture in a synthetic work. Real admitted OpenShell screenshot and native Tauri build are required before merge readiness. Shared build slot currently exits 75 because Windows C: has under 5 GiB free.

Parent chose A after source and upstream inspection. Deviations require review and this sketch to be updated with the accepted reason.
