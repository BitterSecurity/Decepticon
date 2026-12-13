# Rust public-web OpenShell isolation — 2026-12-06

The Python agent tools in `packages/decepticon/decepticon/tools/web/search.py`
use `backends/openshell_web.py`. That path creates a dedicated OpenShell
public-web sandbox. Its policy permits public IPv4 HTTP(S) and the fixed DoH
resolver, independent of engagement RoE. The previous experimental Rust
`web_search` and `web_fetch` tools resolved `LocalBindingResolver`, which
requires an approved engagement `plan/roe.json`, then ran the web engine
through that engagement's daemon. This was an observable boundary mismatch.

This change gives the Rust tools a separate `PublicWebSandbox`. It compiles
the Python policy shape, uses a distinct policy/workspace identity for
OpenShell provisioning, checks the gateway's effective policy and loaded ACK,
and executes a fixed argv for the existing Rust sandbox web engine. The
agent cannot supply a shell command or engagement file path. Search and fetch
results still pass through the untrusted-output middleware. The existing
engagement Bash and filesystem tools remain RoE-bound.

The repository pins OpenShell v0.1.11, the latest stable release checked on
2026-12-06. Its native policy restricts network destinations by executable.
The public-web rule allows only public IPv4 addresses on ports 80 and 443 for
`/usr/local/bin/decepticon-sandbox-web`. It does not use the engagement RoE.
The rule uses TLS pass-through, so OpenShell cannot inspect HTTP methods in
HTTPS traffic. The fixed Rust CLI performs GET requests and checks each
redirect destination. See the [OpenShell release](https://github.com/ai-openshell/openshell/releases/tag/v0.1.11)
and [network rule reference](https://docs.nvidia.com/openshell/v0.1.11/how-it-works/policies/network-rules).

The Rust policy's canonical SHA-256 is
`74aee5e230ee832a754846fed95823ff90e25a562a4cc37a458496201f70750e`.
The Rust policy test compares the Python destination rules while replacing
the binary identity. It checks the hash, 116 public IPv4 CIDRs, blocked
private/metadata samples, and the OpenShell protobuf fields. The fixed-command
test checks argv separation and the public-web environment markers. Graph
tests cover fetch/search tool output and workspace validation.

## Verification

The policy and fixed-argv Rust tests passed. The Quantum Agent's seven focused
web tests passed after the latest source change; one live gateway test remains
ignored pending the image build. The standalone Rust web crate's
full `cargo +1.100 test --locked --all-targets` run passed after supplying a
task-local `libclang` to the host build. Its CLI fetched
`https://example.com/` with `ok=true`, `weak_ok`, and 577 content characters.
A DuckDuckGo search for `Rust programming language` returned 10 results with
`https://rust-lang.org/` first. These two network calls ran on the host, so
they do not prove OpenShell enforcement.
Repeating both calls on the host with `DECEPTICON_MANAGED_SESSION=1` and
`DECEPTICON_OPEN_WEB_SESSION=1` produced the same fetch result and 10 search
hits through the managed-session DNS path. These markers alone do not create
an OpenShell sandbox.
The standalone CLI refused `http://127.0.0.1/` before a network connection;
its trace recorded `ssrf_blocked:ip_blocked:127.0.0.1`.
With `DECEPTICON_MANAGED_SESSION=1` but no public-web marker, the CLI exited
with status 2 before a request and reported that a public-web session is
required.

The OpenShell v0.1.11 gateway reported healthy. An ignored Rust integration
test created a policy-bound sandbox from a temporary image derived from the
previous published sandbox image. The temporary image adds the tested Rust
binary and makes `/workspace` writable, matching the repository Dockerfile.
The test fetched `https://example.com/`, searched DuckDuckGo, and refused
`http://127.0.0.1/` inside that sandbox. The Rust host checked the effective
policy and loaded acknowledgment around each Rust web CLI command. Gateway
logs show the fixed `/usr/local/bin/decepticon-sandbox-web` argv for the fetch
and search executions. This proves the SDK and OpenShell path. The temporary
image does not prove the final Dockerfile builds.

The same live test ran `/usr/bin/curl --max-time 5 https://example.com/`
inside the public-web sandbox after the permitted Rust fetch succeeded. The
command exited nonzero. That exit code alone does not identify the cause.
Manual inspection of the supervisor log for that sandbox at
`2026-12-06T13:34:24.513Z` found
`DENIED /usr/bin/curl(168) -> example.com:443` with
`reason:transparent_tcp_policy_denied`. The correlated log identifies the
native process-specific network rule as the cause for this run.

The first full sandbox image build exposed a missing `git` in the Rust build
stage; the Dockerfile now installs it. GitHub's sandbox Docker build passed on
PR head `dcc3cd8d` in [the Docker job](https://github.com/BitterSecurity/Decepticon/actions/runs/47658789610/job/146111345909).
After merging the latest main, the Rust public-web tests passed 2/2, web graph
tests passed 7/7, the public policy test passed 1/1, and Clippy for the runtime
library and binaries passed with `-D warnings`. One live test remained ignored
in the focused suites because its temporary gateway and image had been cleaned
up after the earlier measurement. The production Dockerfile build and full
runtime test suite remain unverified locally: the shared build coordinator
requires at least 25 GiB free on C:, while the machine had about 20 GiB. A
hosted Docker pass does not replace those local gates. This change is not a
default Compose cutover or a v3.0.0 release.

On 2026-12-07, this branch merged remote `main`
`a7c18310caa5347fd0df6d7e66bf1fe64dd6fb4b`, including the public
Harness 0.0.2 and role-model updates. The merged Rust library test run passed
287 tests with two environment-dependent tests ignored. Library and server
binary Clippy passed with `-D warnings`, and `cargo fmt --check` passed. The
shared coordinator still could not admit a full local sandbox image build:
the measured Windows C: free space after those checks was 21,017,026,560
bytes, below its 25 GiB requirement. The final image and default CLI/TUI
integration remain unmeasured, so this PR remains a draft.

The branch then merged `main` at
`3022d2c2dfad7deade7fd0ce8f24fb1974d7a92b`. The only code conflict
was `web.rs`: main had moved the old shell quoting helper for the admitted
scanner, while this branch already replaced that web command path with an
argument vector. The merged tree keeps the public-web argument vector and
main's shared shell helper for `scan_shard`. Rust format and `git diff --check`
passed on this merged source. The earlier Rust and OpenShell measurements do
not cover this final head; a local image build and repeat live test remain.

On 2026-12-07, the branch merged current main
`77981e7c69e4e3053ce9b133a8b725de4d3cc079`. The only conflict was the
root change history: this branch's proposed #1257 entry and main's merged
#1283 entry were both retained, while the duplicate proposed #1274 entry was
removed because main already records it as merged. `server.rs` merged
automatically and still creates the independent public-web sandbox and the
engagement-bound Bash backend. `cargo +1.100 fmt --all -- --check` and
`git diff --check` passed on this source. No Cargo compile, final Docker build,
or live OpenShell rerun was performed after this merge; C: free space was
about 7.43 GiB, below the shared focused and full-build admission thresholds.

On 2026-12-08, branch commit `3972d25f` merged main `b7af821d` with only
`CHAGELOG.md` in conflict. The current code head passed two focused
`sandbox::public_web::tests`; the live OpenShell search test was ignored
because it needs a gateway and a sandbox image containing the Rust web
binary. Rustfmt and diff check passed. The shared build policy was changed
to require 5 GiB free on C:. A serial all-targets Rust test was queued, then
cancelled before admission when a separate Windows build reduced C: free
space to 5.47 GiB and was still growing. Full tests, Clippy, the final
sandbox image and a live public-web run remain unmeasured on this head.

After C: free space recovered above 5 GiB, the same code head passed locked
`cargo +1.100 test --all-targets --quiet -- --test-threads=1`: 356 library
tests passed and seven were ignored, followed by two server, four time-window
and one operator API tests. The live-model test was ignored. All-targets
Clippy with `-D warnings` passed. The sandbox image and live public-web run
remain unmeasured, so this PR is still a draft.

## Latest main source integration (2026-12-08)

A clean verification worktree merged PR #1257 with remote main
`75e3f1ddf7b928fa3d05ddd511999d7600badfc8` without rewriting history.
Only `CHAGELOG.md` conflicted; the newer merged entries and the proposed
public-web entry were retained. The combined source passed
`cargo +1.100 fmt --all -- --check` and `git diff --check`.

Windows C: had 5,308,047,360 bytes free after the source checks, below the
user-set 5 GiB build admission. Current-head Cargo, final sandbox image and
live OpenShell search/fetch remain unmeasured. The PR remains a draft.

## Latest main and Rust checks (2026-12-13)

Branch merge `11364fc0` incorporates `main` at `f51d7a89` without rewriting
the PR branch. The `CHAGELOG.md` conflict kept both the public-web proposal and
the newer main entry. The `web.rs` conflict arose because main still had an
inline test module while this branch moved web tests to `web/tests.rs`. The
merged source keeps the separate public-web executor and adds a regression
that checks an SSRF refusal in the response trace takes precedence over
terminal retry advice. No engagement RoE guidance was restored to public-web
output.

`cargo +1.100 fmt --all -- --check` and `git diff --check` passed. The focused
`web::` run passed eight tests and ignored one test that requires a live
OpenShell gateway and a sandbox image with the Rust web binary. The locked
all-targets Rust suite exited 0 with existing environment-dependent ignores.
All-targets Clippy with `-D warnings` exited 0. The Cargo commands used
`scripts/dev-rust.sh` and the shared build slot. C: had more than the required
5 GiB before the runs.

This branch still uses the mainline OpenShell v0.1.11 SDK and images. PR #1270
proposes v0.1.12 but remains draft because the live Docker driver omits the
workload-identity condition required by Rust admission. The final Decepticon
sandbox image and live public-web search/fetch were not rerun on this head.
The default Compose service remains Python, and this is not a v3 release gate.

## Dedicated public-web image (2026-12-13)

The previous live test used a temporary image derived from the engagement
sandbox. That kept the final-image gate open and coupled general web access to
an image containing engagement tools. The current change builds
`decepticon-public-web:local` from `runtime/sandbox-web` in
`containers/public-web.Dockerfile`. Its final stage contains the Rust web CLI,
CA certificates and a nonroot workspace. The `openshell` Compose profile
builds the image before starting the gateway. The Quantum server selects it
independently from `DECEPTICON_OPENSHELL_IMAGE`; an explicit
`DECEPTICON_PUBLIC_WEB_IMAGE` can replace it with a compatible image.
The sandbox name now starts `dcptw-` and binds the policy, workspace, and
selected image reference. This prevents an older `dcpt-*` public-web sandbox
from the engagement image from being reused after the upgrade. The Rust host
checks the gateway's reported image reference before and after each command.
Because the default `:local` tag is mutable, rebuilding that tag still
requires deleting existing `dcptw-*` sandboxes before the next web request;
changing to a new immutable image reference creates a new binding.

The live test no longer treats `/usr/bin/curl` exiting nonzero as a policy
proof, because the dedicated image has no curl binary. It still checks the
fixed Rust CLI through OpenShell, public fetch and search, and private-address
refusal. The earlier supervisor-log observation above applies to its earlier
temporary image, not to this image.

The current source built `decepticon-public-web:local` successfully through
the shared build slot. The resulting image ID was
`sha256:f7b2f72849480ef877f3c6b7d09325fc0f94a5f990b467bc62a5b9315d9eb018`.
Running its `--help` command without a network succeeded. Compose started the
web image preparation container and gateway in an isolated project; both
one-shot preparation containers exited 0. The gateway reported its listener
ready, and a separate container connected to its port.

The current Rust library test binary ran in Ubuntu 24.04, which supplies the
glibc version required by the host-built test executable. Its ignored live
test passed 1/1 with 395 other tests filtered. The test used the final image
through the OpenShell SDK, fetched `https://example.com/`, searched
DuckDuckGo, and received an SSRF refusal for `http://127.0.0.1/`.
Gateway logs reported the policy as loaded and three fixed Rust CLI executions.
The actual workload container used the image ID above and ran as UID:GID
`1000:1000`. This measures the final public-web image and OpenShell path; it
does not exercise the default Python Compose agent, CLI/TUI, or a production
release image. The test sandbox, temporary gateway and data were removed after
the run. The verified web image was retained for further local checks.

The first image-binding live run exposed OpenShell's 19-character sandbox-name
limit: `dcpt-web-` plus the digest was rejected at 23 characters. The name is
now `dcptw-` plus 13 digest characters, and the regression test asserts its
length. On the corrected current source, three focused web tests passed, with
the live test intentionally ignored in that focused run. The ignored live test
then passed 1/1 with 396 other tests filtered, using the same final image ID
above. The gateway reported the new policy as loaded and three fixed CLI
executions. The actual `dcptw-*` workload ran as UID:GID `1000:1000`. Its
successful run includes the new image-reference observation before and after
each command, the public fetch and search, and private-address refusal. The
second test sandbox, gateway, temporary data, and `.env` symlink were removed.

On that corrected source, locked all-targets Rust tests passed: 389 library
tests passed with eight existing ignores; the other target groups passed
6, 2, 4, and 2 tests, with two additional ignores. One ignored test requires
a real model and key file. All-targets
Clippy with `-D warnings`, Rustfmt, Compose rendering with the task-local
`.env` symlink, and `git diff --check` passed. The OpenShell integration test
was run separately with the gateway and was not counted among the ignored
all-targets tests. Windows C: had about 16 GiB free after verification, above
the 5 GiB admission threshold.
