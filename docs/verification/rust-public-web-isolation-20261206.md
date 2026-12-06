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

The full sandbox image build exposed a missing `git` in the new Rust build
stage. The Dockerfile now installs it, but the retry is waiting for the shared
build coordinator's 25 GiB C: minimum. A live OpenShell fetch/search run and
the full Rust runtime verification remain pending. This change is not a
default Compose cutover or a v3.0.0 release.
