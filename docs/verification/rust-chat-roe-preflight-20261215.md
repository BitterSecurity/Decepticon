# Rust local RoE preflight, 2026-12-15

This change adds a read-only `POST /_decepticon/roe/preflight` contract for the
planned chat-first engagement service. It distinguishes the Go launcher's
two-field direct machine RoE from a reviewed operator RoE. The latter must
carry matching human and machine target sets after normalization. Both forms
must have a stable work slug, machine targets that the current policy compiler
can enforce, and valid positive execution windows. The response hashes the
exact request bytes. No route writes an RoE, records approval or starts a run.
For reviewed documents, every execution interval must also remain inside the
inclusive human start/end dates in UTC. The end of an interval may equal
midnight UTC immediately after the human end date because it is exclusive.
The Go writer is pinned to the shared `go-direct-roe.json` fixture at a fixed
time, and the Rust loopback test sends those exact bytes to the new route.

The existing `POST /_decepticon/roe/validate` contract remains the CLI import
shape check. A successful response from that older route does not imply that a
machine RoE is present. A direct Go document can pass the new preflight for
legacy recognition, but it has no authorization reference and is not a new
chat approval candidate. The future native service must verify work identity,
show the exact bytes to the operator, record an approval receipt and publish
create-only `plan/roe.json` before execution.

## Local results

| Command | Result |
| --- | --- |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test operator_api` | 5 passed, 2 ignored Node.js live tests. The new loopback test covers both formats, raw-byte hashing, scope mismatch, missing or backwards windows, reviewed UTC date bounds, unsupported fields and missing machine scope. |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test operator_api live_cli_scope_import_uses_rust_roe_preflight -- --ignored` | Passed against Node.js v24.13.0 and the Rust loopback server. |
| `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --tests -- -D warnings` | Passed. |
| `go test ./internal/engagement` from `clients/launcher` | Passed, including exact-byte comparison of Go output and the shared fixture. |
| `bash scripts/dev-rust.sh fmt --all` and `git diff --check` | Passed. |

The UTC date-bound regression failed before the fix with `machine window starts
before reviewed dates: left: 200, right: 422`. The focused test then passed
after rejecting out-of-range machine windows; it also accepts an interval
ending exactly at midnight UTC after the inclusive human end date.

These checks do not exercise the future approval receipt, create-only file
write, native desktop, live OpenShell policy or one-sandbox isolation. The
reported policy hash is a compiler result under this process's settings, not
proof of a live sandbox. The current public-web sandbox still creates a second
OpenShell sandbox; that path remains a separate migration gate. GitHub Actions
results are not substituted for these local checks.
The free-text operator `testing_window` is not parsed against the machine
intervals. A later review UI must show the machine intervals directly.
