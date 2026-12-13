# Rust OpsControl migration check

The source base was `origin/main` at `a46130eb25dcc9a5eb3c98e928e59d95014a959d`.
The Python reference is `tools/ops/client.py`, `tools/ops/tools.py`, and
`middleware/opscontrol_notifications.py`. The Rust port uses the existing
`reqwest` Unix socket transport. It adds four coordinator tools and the
`opscontrol-notification` middleware in the role's recorded slot order.

## Local results

The focused `opscontrol::tests` suite passed 2/2. Its test daemon accepted
real HTTP requests on a temporary Unix socket. It checked the start route,
encoded engagement query, `starting` to `running` to `stopped` reminders,
deduplication, and isolation from another engagement's workload. The
same socket test ran the Quantum coordinator graph with a scripted test
model, called `ops_start`, and observed the trusted `eng-1` query on the
daemon request. The scripted model is compiled only under `#[cfg(test)]`;
the server still constructs `ChatOpenAi` from its required model settings.
The existing `agent::tests` suite passed 16/16 after the graph builder change.
The server now shares one notification middleware across graph recompiles;
the socket test exercises deduplication through a cloned middleware handle.
The tool obtains its engagement tag from the run's `configurable` context,
with the Python-compatible operator environment fallback. It does not read
the agent's checkpoint state to choose the tag.
The socket-selection test covers an absent implicit path, an absent explicit
path, an empty explicit path, a stale socket, a dangling symlink, and a
reachable socket. The server now stops startup on the configured or present
but unreachable cases instead of silently dropping the four tools. An absent
implicit socket still permits the development server to start without them.
The focused OpsControl test run passed 3/3 after this change; the separate live
daemon test remained ignored. Cargo reported one unused-field warning, which
was removed after the run. The final source passed the focused OpsControl
tests again on 2026-12-07: 3 passed, 1 intentionally ignored. A package-scoped
server and library `cargo +1.100 check --locked` passed in 2m 49s.
Before this socket-selection change, `cargo +1.100 check --locked --lib --bins`
and Clippy for library, binaries, and tests with `-D warnings` passed. Cargo
commands used the shared build
coordinator with the existing target directory. `cargo fmt --check` and
`git diff --check` passed.

The installed Decepticon 2.0.0 launcher daemon was also started in an
isolated `/tmp` home. The Rust client's ignored live test passed 1/1 by
connecting to its Unix socket and reading `/v1/health` and `/v1/profiles`.
No workload was started or stopped. The daemon exited normally and the
isolated directory was removed. This confirms the read-only wire contract
against a real launcher daemon, but not the current source build or a full
agent run.

The final source was rechecked against a second isolated installed launcher
daemon on 2026-12-07. Its owner-only socket returned HTTP health `ok: true`
with 12 allowlisted workloads; the Rust opt-in read-only test passed 1/1.
The daemon exited normally and its temporary run directory was removed. The
branch then merged `main` at `a7c18310caa5347fd0df6d7e66bf1fe64dd6fb4b`
without rewriting history. That merge brings published Harness 0.0.2 and
role-model fallback profiles into the same server; the merged package check
passed in 1m 10s. The merged-source focused OpsControl suite passed 3/3 with
the live test intentionally ignored after a 2m 09s dependency rebuild. The
full library suite passed 292 tests with 2 intentional live-test ignores.
Package Clippy and library/test-target Clippy passed with `-D warnings`;
format and diff checks passed. A package-wide `cargo +1.100 test --locked -p
decepticon-quantum-runtime` also exited successfully after 47.65s of
incremental compilation, covering the library, server binary, integration
tests and doctests on this merged head.

## Cutover gate

The default Compose service still starts Python LangGraph. It does not mount
the OpsControl socket into the experimental Rust image. An actual launcher
daemon, Rust server, model call, and CLI/TUI run have not yet been measured
together. This port is not evidence of full Python-to-Rust parity or a v3.0.0
release. The full production Docker build was not run because the shared
build coordinator required at least 25 GiB free on C: and the machine had
about 20 GiB free at this check.

The local launcher socket at `$HOME/.decepticon/run/ops.sock` was a stale
inode: `stat` reported mode `0600`, owner UID/GID `1000:1000`, and `nc -zU`
returned connection refused. The Rust image runs as UID/GID `10001:10001`.
An existing non-root Rust image mounted this socket read-only. Inside the
container, `stat` still reported `0600 1000:1000`, and `test -r` returned
`denied` under UID/GID `10001:10001`.
Running that same image with `--user 1000:1000` returned `readable`. This
supports a runtime UID mapping for the Linux launcher, but it does not prove
the corresponding macOS or Windows Docker Desktop behavior.
The launcher overlay currently mounts this socket into the `langgraph`
service only. A cutover must preserve the socket's owner-only grant while
making it reachable by the non-root Rust container; this PR does not change
the launcher overlay or the socket's permissions.

After merging `main` at `3022d2c2dfad7deade7fd0ce8f24fb1974d7a92b`,
Rust format and `git diff --check` passed. The merged source includes newer
scanner tools; the earlier full package results do not cover this final head.
The current-source image, live launcher socket and CLI/TUI cutover still need
measurement before the draft can be marked ready.

After merging current `main` at `77981e7c69e4e3053ce9b133a8b725de4d3cc079`,
the role selector also includes the merged plugin contracts. Rust format and
diff checks passed on this combined source. Cargo tests and Clippy must be
rerun when C: reaches the shared 10 GiB threshold; the current-source image
and CLI/TUI flow still require the 25 GiB image gate.

On 2026-12-08, branch commit `e515071d` merged main `299db997` with only
`CHAGELOG.md` in conflict; both the OpsControl proposal and newer main
history were retained. The focused OpsControl tests passed 3/3 with one
live-daemon test ignored. A parallel full run passed 356 library tests but
failed the unrelated `references::hydrate` cache invalidation test: the
assertion expected the old chapter but saw the new chapter. This is
consistent with another test clearing the shared methodology cache, though
the exact concurrent caller was not observed. That test passed alone. The
full locked offline all-targets run with `--test-threads=1` passed 357 library
tests with seven ignored, plus two server, four time-window and one operator
API tests; one live-model test remained ignored. All-targets Clippy with
`-D warnings` passed. The parallel failure remains a test-isolation concern,
not a clean parallel-suite result. Current-source launcher/model/CLI/TUI and
final image measurements still remain open.

On 2026-12-08, branch commit `414d0435` merged main `b7af821d` after the
model output-cap change. At this combined code head, three focused
OpsControl tests passed and one live-daemon test was ignored. Locked
`cargo +1.100 test --all-targets --quiet -- --test-threads=1` passed 361
library tests with seven ignored, plus two server, four time-window and one
operator API tests. All-targets Clippy with `-D warnings`, Rustfmt and diff
check passed. The shared build policy admitted the run with about 9.85 GiB
free on C:. The live launcher socket, model, CLI/TUI flow and final image
remain unmeasured. The earlier parallel test failure still needs an
independent test-isolation fix.

## Latest main source integration (2026-12-08)

Merged remote main `75e3f1ddf7b928fa3d05ddd511999d7600badfc8`
into the existing clean #1259 task branch without rewriting history. Only
`CHAGELOG.md` conflicted; the proposed OpsControl entry and newer merged
history were retained. On combined code head `5992836d`, Rustfmt, locked
Cargo metadata without dependency builds, and `git diff --check` passed.
The previous Rust test and Clippy results predate this merge.

Windows C: free space was 5,356,646,400 bytes after source checks, below
the user-set 5 GiB build admission. Current-source Cargo, a real launcher
socket and model turn, final image, and CLI/TUI behavior remain unmeasured.
This PR remains a draft.

## Current main integration (2026-12-13)

Merged `main` through `2248489db3db1be6f77829a77600186c860e3000`
without rewriting the task branch. The coordinator now registers both the
OpsControl and newly merged budget middleware. The OpsControl test fixture was
updated for the new optional budget field. At the combined source, the focused
OpsControl run passed three tests with one intentional live-daemon ignore.
The locked, serial all-targets Rust package suite passed. Rustfmt,
`git diff --check`, and all-targets Clippy with `-D warnings` passed through
the shared build slot.

An installed Decepticon 2.0.0 launcher daemon was started with an isolated
temporary home. Its Unix socket was mode `0600`, owned by UID/GID `1000:1000`,
and returned `ok: true` and backend `docker-compose` from `/v1/health`.
The current-source ignored Rust read-only integration test then passed 1/1
against that same socket, checking health and profile responses without
starting or stopping a workload.
Rendering the base, Quantum and launcher OpsControl Compose overlays in that
order mounted both `/workspace` and the socket into the Rust service with
`user: 1000:1000`. An existing Rust image run under that UID could read and
write the bound socket. No workload was started or stopped. These checks
establish Linux socket reachability and Compose wiring; a current-source
launcher binary and model-mediated workload transition remain to be measured.

The current-source `containers/quantum-agent.Dockerfile` built through the
shared slot after the 5 GiB admission recovered. Image
`sha256:1623a7e7a2dcbf7e679098dcb3527866b3714aec6f9831deec47482f4c23582a`
is 56,851,769 bytes in Docker inspect. Its server binary SHA-256 is
`79076da292e79679e98c20748d5c9b450b6731de29b2d53cad97dfcad429dd5c`.
An isolated container ran the image as UID:GID `1000:1000` with the real
launcher socket bind at mode `0600` and the same owner. `/ok` returned HTTP
200, `/assistants/search` returned HTTP 200 with the coordinator registered,
and a stateless coordinator `/runs/wait` returned HTTP 200 with the mock
model's `OpsControl tools are available.` answer. The mock captured 22 tool
definitions, including all four `ops_*` tools. It did not request any tool
call, so no workload was started or stopped. This proves image startup,
socket access and model-facing tool registration for the current Rust source;
real provider behavior, a workload transition through the model, and full
CLI/TUI use remain outside this unit's measurement.
