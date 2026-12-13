# Rust browser tool bridge — 2026-12-07

Draft PR: [#1286](https://github.com/BitterSecurity/Decepticon/pull/1286). Parity issue: [#1261](https://github.com/BitterSecurity/Decepticon/issues/1261).

## Scope and design

The Rust Quantum runtime exports `admitted_browser_tools(resolver, provider)` with all 33 names,
descriptions, and Pydantic JSON schemas from the Python `agent_browser_tools()` surface.
Provider `none` returns no tools. Each call reads the trusted engagement `workspace_path`,
resolves its current `LocalBindingResolver` policy binding, and sends a fixed
`python3 -I -m decepticon_sandbox.browser call --request-stdin` command with
bounded JSON stdin through the admitted OpenShell `/execute` route. The sandbox-side Python browser implementation and
OpenShell network and filesystem policy remain the execution boundary. The
bridge does not add a second target-scope policy.

When the Quantum server has an OpenShell endpoint, it creates the browser
tools with the same local binding resolver as Bash and the public web tools.
The server reads `DECEPTICON_BROWSER_PROVIDER`; an unset or empty value uses
`obscura`, and `none` exposes no browser tools. Role selection attaches the
group after Bash for `recon`, `osint_operator`, `exploit`, and
`finding_verifier` (the Rust graph name for Python `verifier`). The plugin
graph name `verifier` selects the same browser group if registered later. The
coordinator, analyst, phisher, and the other plugin roles do not receive the
browser group.

Two shapes were considered: one generic browser tool carrying an action name,
and a declarative list of individual Quantum tools backed by one runner adapter.
The latter preserves the model-visible Python tool names and argument contracts.
The checked-in JSON snapshot was extracted from the Python Pydantic schemas and
`_SPECS` table. It must be refreshed when that Python contract changes.

The adapter omits null arguments recursively, matching the Python tool's
Pydantic `model_dump(exclude_none=True)`. It validates URL schemes before
transport, uses compact JSON in the route's optional Base64-encoded stdin, computes the Python timeout
formula, parses the final JSON object in runner output, and formats success,
artifacts, and structured errors for the model. A missing or malformed trusted
workspace is refused before policy resolution. The exact `/workspace` default
is accepted. The supplied resolver alone
selects the admitted OpenShell session.

## Verification and limits

Checks on isolated branch `feat/quantum-browser-tool-bridge`, based on
`origin/main` `77981e7c69e4e3053ce9b133a8b725de4d3cc079` and stacked on
draft PR #1285's Exploit and OSINT role changes. The measured Cargo results
below predate this stack merge and do not validate its combined source:

| Check | Result |
| --- | --- |
| Python source AST/Pydantic extraction | 33 tool schemas captured in the JSON snapshot. |
| `cargo +1.100 fmt --all -- --check` | Passed. |
| `git diff --check` | Passed. |
| Current-source Python browser runner test | 20 passed with system Python and `PYTHONPATH`; system pytest warned that `asyncio_mode` is unknown. An exact 256 KiB stdin request and runner oversize rejection passed. |
| Current-source sandbox kernel subprocess stdin | Direct `SandboxKernel().execute("cat", stdin=...)` returned the exact JSON input and exit 0. |
| Current-source FastAPI `/execute` tests | Not run: system Python lacks `fastapi`; collection of the server test failed. An offline install into `/dev/shm` failed for insufficient tmpfs space and the partial directory was removed. No project dependency store or C: target was changed. |
| `cargo +1.100 test --locked --lib browser::tests` | 6 passed before the last recursive-null restoration and role wiring; final source rerun pending. |
| `cargo +1.100 test --locked --quiet` | 359 library, 2 server, 4 API, and 1 other test passed before the last recursive-null restoration and role wiring; 7 environment-gated tests ignored. |
| `cargo +1.100 clippy --locked --all-targets -- -D warnings` | Passed before the last recursive-null restoration and role wiring; final source rerun pending. |
| Final focused Cargo admission | Deferred by the shared coordinator at 7.5 GiB C: free; 10 GiB required. No final-source test was started, including the new stdin path. |
| Current-source image and live OpenShell browser flow | Not run; C: was 8.7 GiB after the full Rust suite, below the 25 GiB Docker admission. |

Rust tests use a fake `SessionRequest` behind the real `SandboxDaemonClient`.
They cover the 33 names, provider disabling, actual command and decoded
request, timeout, artifact formatting, error-exit JSON, the valid `/workspace`
default, nested null removal, and rejection of bad workspace, URL, and oversize
request. The reviewer found the initial rejection of `/workspace`; it was
corrected before the measured suite. A later independent review found that
Pydantic recursively removes nested `None` values. The Rust adapter now
mirrors that behavior, and its final stdin path still requires a Cargo rerun once
the machine has at least 10 GiB free on C:.

The role-selection test covers the four Python browser roles, the verifier
alias, Bash-before-browser ordering, and exclusion from unrelated standard
and plugin roles. It is source-only until the same Cargo gate can run.

The adapter now accepts the Python runner's full 256 KiB request limit. Its
short fixed command uses `--request-stdin`; the `/execute` route validates and
forwards UTF-8 stdin without temporary files. The previous `--request-b64`
runner argument remains available to existing clients. The Rust client and
Python daemon must be built together before a live request can use the new
route. Quantum's schema validator coerces values and drops
unknown properties even where Pydantic `extra=forbid` rejects them; that input
error difference remains. Python's plugin-provided replacement of the entire
OSS browser tool group has not been ported. The draft Quantum Compose preview
now forwards `DECEPTICON_BROWSER_PROVIDER`. The optional six plugin graphs,
including `verifier`, remain unregistered; only the standard
`finding_verifier` role can receive the browser group today. This is not
evidence of end-to-end browser parity or v3.0.0 readiness. No real browser,
OpenShell session, CLI, or TUI was exercised here.

Draft PR #1285 supplies the Rust `exploit` and `osint_operator` non-browser
tool order beneath this branch. The combined `exploit` role selects its four
reference tools, then admitted Bash, then admitted browser tools. A final-source
Cargo rerun is required to verify the combined role wiring. `finding_verifier`
also lacks the workspace validation tool tracked by draft PR #1263. The
browser group's placement does not establish complete role parity.

## Current stacked-source Rust verification (2026-12-08)

Merged updated #1285 head `6446025b` into #1286 without rewriting history.
The merge retained the proposed browser entry, current main history, and both
OSINT/Exploit evidence additions. On code head `63171564`, the Python browser
contract suite passed 20/20, Rust `kg_compat::tests` passed 5/5, and Rust
`browser::tests` passed 6/6. The serial full Rust library suite passed 378
with seven existing environment-dependent tests ignored. Library/binary
Clippy with `-D warnings`, Rustfmt, locked Cargo metadata, and diff check
passed. Cargo commands used the shared build coordinator and a RAM target.

An all-targets test command was submitted after the library suite, but the
shared coordinator returned 75 before starting it because Windows C: free
space fell below the user-set 5 GiB admission while another task used the
slot. It is unmeasured. The final image, FastAPI route, and live OpenShell
browser flow also remain unmeasured; this PR stays draft.

## Current stacked base integration (2026-12-13)

Merged updated #1285 head `c5554ac361743bbf76f2be44638e7e3b30f0862c`
without rewriting history. The merge preserves browser tool registration,
the latest budget middleware, and the public-web transport in the Rust server.
The browser and OSINT changelog entries and both sets of verification records
remain. Rustfmt and diff checks passed. The previous 20 Python browser tests,
six focused Rust browser tests, serial Rust library suite and Clippy results
predate this combined head. Current-source tests, a current sandbox image and
a benign OpenShell browser flow remain required before review readiness.

## Merged OSINT base and Python CI correction (2026-12-13)

After #1285 squash-merged into main `4c93349f`, this branch merged that main
without rewriting history. The browser tool registration and the finalized
OSINT/Exploit source are both present; Rustfmt and diff checks passed. The
current-source Python browser contract test passed 20/20. GitHub's Python
CI then found one real type error: `SandboxKernel.execute` accepted the new
optional `stdin`, while `SandboxBase.execute` still overrode it without that
keyword. The adapter now accepts and forwards `stdin`, retaining the
`ExecuteResponse` conversion. The repository's `make ci-lint` mirror passed:
Ruff check and format passed and basedpyright reported **0 errors** (1,025
pre-existing warnings). The installed local uv emitted a non-fatal warning
about the newer `exclude-dependencies` setting. Its task-local 701 MiB
virtual environment and generated typecheck report were removed after the
successful result. Current-head Rust, final sandbox image and live browser
flow remain required before review readiness.

## Latest-main integration (2026-12-13)

Merged remote `main` `06b22fc3` into this task branch without rewriting its
history. The merge retained the browser group and the newly merged KG slot:
the specialist role registry selects browser tools before adding KG tools,
and the server retains both the admitted KG backend and browser resolver.
The current Python browser contract suite passed 20 tests; its Obscura
integration case was skipped because the binary is installed in the sandbox
image, not the host Python environment. The current Rust browser unit suite
passed six tests, while its new opt-in OpenShell test was ignored. The locked
serial all-targets Rust suite and all-targets Clippy with `-D warnings` passed.
Rustfmt and diff checks also passed.

The live test allows only the benign `example.com` target, resolves a real
OpenShell session, sends `capabilities`, `tab_list`, `navigate`, and `snapshot`
through the same bounded stdin route as the production tool, confirms that
the DOM snapshot contains `Example Domain`, and deletes its own sandbox. The host
workspace identifies the OpenShell binding; the runner's working directory
inside that sandbox is always `/workspace`. The Rust command was corrected
to pass that sandbox path even when the host workspace is nested. The opt-in
test passed **1/1** in 11.83 seconds against the current-source verification
image and the local OpenShell v0.1.12 gateway.

Two full sandbox builds were interrupted by a separate machine resource
guard with SIGINT (exit 130) while C: remained above the user-set 5 GiB
admission. The original admission policy was restored. To avoid rebuilding
Kali and the unchanged Obscura binary, a thin verification image copied the
current `packages/decepticon/decepticon_sandbox` tree over the locally
verified #1300 sandbox image
(`sha256:1f7dd8f7b4238652e756e318844846eeabf115e6914828a5e8fd9c363fbd5046`).
The Dockerfile used `FROM decepticon-sandbox-pr1300:local`, that `COPY`, and
`RUN python3 -I -m decepticon_sandbox.browser providers`; it was built through
the shared slot with a zstd level 1 image export. The resulting image is
`sha256:ec32ad47c514125408ce79089ea6ba1e6580da6ec7614b80ac2ac4d5196eb8de`
(1,306,324,739 bytes). The base contains Obscura `0.1.0-dev+3bae609`;
this PR changes no sandbox Dockerfile or image input outside the copied
Python package. A complete production Dockerfile rebuild was interrupted,
so that build remains a later release gate. A real model-driven API browser
turn and CLI/TUI parity remain unmeasured and belong to the v3 parity gate.
