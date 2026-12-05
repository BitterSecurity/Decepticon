# Rust sandbox web Phase 0 route boundary verification

Source: `packages/decepticon/decepticon_sandbox/web/phase0.py` at the stacked
base. This unit ports route decisions and attempt records into the standalone
Rust crate. The active OpenShell `/execute` command still uses Python.

## Shape decision

Two shapes were considered after tracing the six source routers and their
`_fetch_core` call site:

1. A declarative route plan followed by a generic interpreter. X timeline
   retries, Reddit feed checks, JSON fields and yt-dlp errors would require
   route-specific branches inside the interpreter.
2. One `phase0` module with a function per platform and a small async
   `Phase0Client` callback for official HTTP and yt-dlp. A single gate checks
   each HTTP target before dispatch; YouTube uses the same RoE then SSRF order
   with its source-specific attempt notes.

Shape 2 keeps route order and attempt state in the platform function and leaves
network sessions and process execution to later adapters. The request contract
includes the source's `safari` identity and exact Accept and Accept-Language
headers. Rust callers supply the timeout; Python defaults to 15 seconds. The
callback must enforce RoE and SSRF on every HTTP redirect hop. A future
yt-dlp adapter must run under the admitted
OpenShell network policy. This unit checks only the initial YouTube URL before
calling the yt-dlp callback; it does not inspect the subprocess's later URLs.

## Source comparison

`runtime/sandbox-web/tests/generate_phase0_fixtures.py` imports the active
Python router. Its 25 deterministic route cases replace `_cffi_get` and
`subprocess.run` with scripted responses, and replace DNS classification with
an explicit allowed result. The checked-in fixture records the result and
callback order for Reddit RSS/JSON, X tweet/oEmbed/timeline, YouTube, GitHub,
npm and PyPI. It includes Unicode content length, a spoofed host, a malformed
bracket host, invalid port text, reserved paths, JSON parse failures, Python's
non-finite JSON numbers and missing yt-dlp. Rust compares every result field,
request URL and timeout. The Phase 0 parser shares the validator's Python JSON
token handling; a truthy replacement preserves `bool(NaN)` and both infinities
without changing the validator's JSON shape decisions.

The generator separately calls the original `_cffi_get` without replacing it
for two refusal cases. These record that RoE runs before SSRF and that each
refusal raises `_PhaseBlocked` with the source error text. A Rust unit test
checks those records against the private target gate; additional integration
tests use a counting DNS resolver to prove that RoE refusal prevents DNS
classification, and that a refused YouTube URL never reaches the subprocess
callback. Malformed bracket errors retain the Python `ValueError` type and
complete message in Rust `route`, so the future fetch-chain wrapper can record
its Phase 0 diagnostic.

The source mock intentionally bypasses `_cffi_get`'s real safety logic in the
25 route cases; the separate low-level gate records and Rust safety tests cover
that boundary. No external HTTP, live WAF, actual yt-dlp or browser was run.

## Local verification, 2026-12-05

- Python 3.13.7 source fixture generation produced 25 route cases and two gate
  records. Regeneration matched the checked-in JSON byte for byte.
- Shared-slot Rust 1.100 focused `--test phase0 --lib` passed 40 tests (37
  library, three integration).
- Shared-slot Rust 1.100 `cargo test --locked --offline --all-targets` passed
  68 tests across the library and eight integration binaries.
- Shared-slot all-target Clippy passed with `-D warnings`; Rust format and Git
  whitespace checks passed.

The first focused run exposed a fixture generator that raised a newly created
class named `FileNotFoundError`, which Python's built-in exception handler did
not catch. The generator now raises the built-in class. A second focused run
exposed YouTube's source-specific `roe_out_of_scope` note, which Rust now
matches. Both corrections passed the focused gate before the final source
comparison and full crate run. The final malformed-host error case was added
and passed the focused gate; the full all-target and Clippy gates were repeated
after that case.

Independent review found a Python compatibility gap when an otherwise valid
JSON response contained `NaN` or an infinity. The shared token parser now
retains Python's truthy field decision, and four new source cases cover all
three non-finite values plus an unrelated `NaN` field. The Phase 0 callback
documentation and header visibility were also corrected during review. The
focused, all-target and Clippy gates passed again at this final source state.

The Rust Phase 0 module is not connected to the existing pooled HTTP adapter,
the active command or the generic grid. YouTube has only a guarded callback
boundary, not a subprocess implementation. Full Docker and public Quantum
package builds remain separate integration work.

## Latest-main acceptance, 2026-12-06

The three PR commits were replayed onto merged `main` at
`0c1730a60cd6d8c3a54a7a408f88ab28dadd82e6`. The implementation patch
under `runtime/sandbox-web/src` and `runtime/sandbox-web/tests` remained
byte-identical after removing Git's blob-index lines from the diff (SHA-256
`641f5ad6475eef994611bad3da8426eb94cc82ce8ef4bb46906ea181466709ad`).
Regenerating the 25 route and two gate records with local Python 3.12 produced
the same checked-in fixture bytes (SHA-256
`e4b96eb8c39933e51b0e0b7aff02194cc248a17dd3f14963bf61c43ffef96037`).
The original Python 3.13.7 comparison above remains the source-version
reference. The active Python command and external network remain outside this
unit's acceptance run.
An independent review of the rebased source passed. The new base's cookie
changes do not interact with Phase 0. HTTP redirects and URLs followed inside
yt-dlp remain the responsibility of future adapters, and a future general
`web_fetch` route must omit engagement RoE while retaining SSRF enforcement.
The future command wrapper must also gate the original URL before selecting
Phase 0, as the active Python fetch chain does.
Shared-slot Rust 1.100 all-target tests passed 68/68 on this latest base,
including the three Phase 0 integration tests.
Shared-slot all-target Clippy passed with `-D warnings`; Rust formatting and
`git diff --check` passed.
