# Rust browser tool bridge — 2026-12-07

## Scope and design

The Rust Quantum runtime exports `admitted_browser_tools(resolver, provider)` with all 33 names,
descriptions, and Pydantic JSON schemas from the Python `agent_browser_tools()` surface.
Provider `none` returns no tools. Each call reads the trusted engagement `workspace_path`,
resolves its current `LocalBindingResolver` policy binding, and sends a fixed
`python3 -I -m decepticon_sandbox.browser call` command through the admitted
OpenShell `/execute` route. The sandbox-side Python browser implementation and
OpenShell network and filesystem policy remain the execution boundary. The
bridge does not add a second target-scope policy.

Two shapes were considered: one generic browser tool carrying an action name,
and a declarative list of individual Quantum tools backed by one runner adapter.
The latter preserves the model-visible Python tool names and argument contracts.
The checked-in JSON snapshot was extracted from the Python Pydantic schemas and
`_SPECS` table. It must be refreshed when that Python contract changes.

The adapter omits null arguments recursively, validates URL schemes before
transport, uses compact JSON and URL-safe Base64, computes the Python timeout
formula, parses the final JSON object in runner output, and formats success,
artifacts, and structured errors for the model. A missing or malformed trusted
workspace is refused before policy resolution. The supplied resolver alone
selects the admitted OpenShell session.

## Verification and limits

Source checks on isolated branch `feat/quantum-browser-tool-bridge` from
`origin/main` `fabb41931e6eb6abffed58c717ae97c53029b6d7`:

| Check | Result |
| --- | --- |
| Python source AST/Pydantic extraction | 33 tool schemas captured in the JSON snapshot. |
| `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` | Passed. |
| `git diff --check` | Passed. |
| Cargo tests, Clippy, live image/OpenShell flow | Pending shared build admission and parent integration review. |

Rust tests use a fake `SessionRequest` behind the real `SandboxDaemonClient`.
They cover the 33 names, provider disabling, actual command and decoded
request, timeout, artifact formatting, error-exit JSON, and rejection of bad
workspace, URL, and oversize request. These tests were written but not run
because machine storage admission was below 10 GiB during implementation.

Linux limits a single argv string to roughly 128 KiB, so the adapter caps its
pre-Base64 JSON document at 95 KiB. The Python runner itself allows 256 KiB.
Large expressions or form payloads accepted by Python therefore need a future
stdin or file transport. Quantum's schema validator coerces values and drops
unknown properties even where Pydantic `extra=forbid` rejects them; that input
error difference remains. The bridge is not yet registered in verifier or
plugin graphs, so it is not evidence of end-to-end browser parity or v3.0.0
readiness. No real browser, OpenShell session, CLI, or TUI was exercised here.
