# OpenShell gateway in `docker compose`

The default sandbox provider is `openshell` (`backends/providers.py`) — every
engagement sandbox is born confined by the kernel policy compiled from its
`plan/roe.json`. That provider needs a running **OpenShell gateway** to admit
against. This stack ships one as a compose service (profile `openshell`) so an
out-of-the-box install can actually run an engagement; without it the resolver
stays unbound and no run can execute.

The gateway, supervisor and sandbox all run OpenShell 0.1.15. Keep the three
components, the Rust `openshell-sdk` and the Python `openshell` package on the
same release. From 0.1.13, OpenShell publishes only the gateway binary; the
Docker, Podman and VM drivers moved to
[ai-openshell/desktop](https://github.com/ai-openshell/desktop), which tags
releases but publishes no binaries, so the official
`quay.io/ai-openshell/gateway:0.1.15` image cannot start a Docker or Podman
gateway. Compose therefore uses `ghcr.io/bittersecurity/decepticon-openshell-gateway`,
built by `containers/openshell-gateway.Dockerfile`: the official gateway image
plus `openshell-driver-docker` and `openshell-driver-podman` built from the
desktop `v0.1.15` commit, installed in `/usr/local/libexec/openshell`. Drop the
image when OpenShell publishes the drivers again. Public
`web_search` and `web_fetch` commands use a separate web sandbox with a
public-IPv4 destination policy and a fixed GET-only command; OpenShell passes
TLS through and does not inspect HTTP methods in this policy. The engagement
sandbox remains RoE-bound.
See [ADR-0020](../adr/0020-public-web-openshell-boundary.md).

## Two replaceable axes (don't confuse them)

- **Sandbox provider** — *what* backs the agent sandbox: `openshell` (default),
  `docker` (no network boundary; tests/benchmarks), or a plugin registered under
  the `decepticon.sandbox_providers` entry point (e.g. a hosted **E2B**
  provider). This is the Decepticon abstraction.
- **Compute engine** — *how* the OpenShell gateway creates sandbox containers
  when the provider is `openshell`: `docker` or `podman` (also `kubernetes` /
  `vm` / external driver). This page is about choosing that engine.

E2B and similar hosted runtimes are **providers** (first axis), not compute
engines. Docker vs Podman is the second axis, selected here.

## Quick start

```bash
make openshell-up                 # ENGINE=docker (default)
make openshell-up ENGINE=podman   # rootless boundary (recommended)
make openshell-down               # tear down (keeps the JWT/data dir)
```

`make openshell-up` brings the whole stack up with `--profile openshell`, sets
the engine-specific env, and points `langgraph` at the gateway
(`DECEPTICON_OPENSHELL_ENDPOINT`). Equivalent manual form:

```bash
DECEPTICON_OPENSHELL_ENDPOINT=openshell-gateway:8080 \
  docker compose --profile openshell up -d
```

Admission is authenticated by default in the shipped TOMLs
(`allow_unauthenticated_users = false`): the SDK `SandboxClient` Decepticon
uses sends no bearer token (unless `DECEPTICON_OPENSHELL_BEARER_TOKEN` is
set, for a gateway configured with a real user-auth provider such as
OIDC), and this stack ships no OIDC provider, so tokenless admission
would fail closed with `UNAUTHENTICATED`. Because the launcher topology
is loopback/bridge-only, `decepticon start` therefore persists the
explicit loopback-scoped opt-in `DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED=1`
into `.env` on first start (with a warning) so the default provider
admits out of the box; an explicit operator value is always respected,
including `0`, which fails closed. `make openshell-up` honors the same
env var manually. See Security notes below.

The released `decepticon-sandbox` image contains both the engagement tools and
the Rust public-web CLI at `/usr/local/bin/decepticon-sandbox-web`. Quantum
uses that same versioned image for its separate `dcptw-*` public-web sandbox;
the two sandbox instances retain different OpenShell network policies. The
release candidate verifies the Quantum web image setting matches the sandbox
image and its recorded digest. Set `DECEPTICON_PUBLIC_WEB_IMAGE` to another
image only when it contains the compatible Rust CLI. After changing the web
CLI source in a checkout, rebuild `decepticon-sandbox` before restarting the
gateway. A sandbox already running from a rebuilt image keeps its old image
bytes. Inspect `dcptw-*` entries with
`openshell sandbox list` and `openshell sandbox get NAME -o json`, then use
`openshell sandbox delete NAME` for those public-web sandboxes before the next
web request. When using an immutable image tag or digest, changing
`DECEPTICON_PUBLIC_WEB_IMAGE` creates a new binding automatically. The new
`dcptw-*` names also prevent reuse of older `dcpt-*` public-web sandboxes.

## Engines

### Podman rootless — recommended

```bash
make openshell-up ENGINE=podman
```

The gateway drives the **user Podman socket**, so a sandbox escape that reaches
it maps to an unprivileged, user-namespaced uid rather than host root (the real
threat-A boundary). This is an officially supported OpenShell driver and —
verified on a real host — needs no custom daemon flags.

Prerequisites: `podman` + `passt`/`pasta` installed and the user socket running
(`systemctl --user start podman.socket`; `sudo loginctl enable-linger $USER` to
persist). The gateway container runs `--userns=keep-id` as your uid so it can
read the host-owned JWT keys and the socket. Data/JWT dir defaults to
`~/.decepticon/openshell` (user-writable; the podman `gateway.toml` is rendered
there with that path).

### Docker — supported (default)

```bash
make openshell-up            # ENGINE=docker
```

The official OpenShell default; lowest friction for existing Docker users. The
gateway holds the host Docker socket:

- **Rootful daemon (out of the box):** that socket is host-root-equivalent —
  **threat A is accepted**. Fine for a single-owner local box; for a stronger
  boundary run the daemon rootless or switch to Podman.
- **Rootless Docker (advanced):** gives the unprivileged boundary. The
  OpenShell docker driver pins the sandbox supervisor to host networking and
  reaches the gateway at `127.0.0.1:8080`; the gateway no longer needs
  `--network host` for that — compose publishes `127.0.0.1:8080` on the
  host loopback, and the supervisor's loopback callback lands on the publish.
  `langgraph` reaches the gateway by compose service DNS
  (`openshell-gateway:8080`), so the older `--disable-host-loopback=false`
  requirement (which existed for the `host.docker.internal` path) no longer
  applies to the control plane. Rootless Docker is still documented but not a
  first-class path — prefer Podman. (Loopback-publish reachability under
  rootless Docker specifically was not live-verified; the Docker-engine
  verification below used a rootful daemon.)

Data/JWT dir is `/var/lib/openshell` (root-owned, created automatically), the
upstream convention.

## How it is wired (topology)

```
langgraph (bridge, decepticon-net) ──openshell-gateway:8080 (service DNS)──▶ openshell-gateway (decepticon-net)
                                                                               │  compute_driver = docker|podman
                                                                               ▼  (user) docker.sock / podman.sock
                                                                             sandbox + supervisor containers
supervisor (host-net) ──127.0.0.1:8080──▶ host loopback publish ──▶ openshell-gateway   (callback)
```

- The gateway joins `decepticon-net` (no host networking) and publishes
  `127.0.0.1:8080` for the API and `127.0.0.1:28081` for health on the host
  loopback only. The compute
  driver forces the sandbox supervisor onto host networking and dials the
  gateway at `127.0.0.1:8080`; the loopback publish forwards that into the
  gateway container, so the supervisor callback works without sharing the
  host network namespace.
- `langgraph` is a bridge container on `decepticon-net` and reaches the
  gateway by compose service DNS (`openshell-gateway:8080`) for both engines.
  The SDK `SandboxClient` takes `host:port` (no scheme) and runs plaintext
  while the gateway has `disable_tls` (acceptable now that the only paths to
  the gateway are the internal bridge network and host loopback).
- **Data dir is bind-mounted at the same absolute path on host and container.**
  The gateway extracts the supervisor binary there and hands that path to the
  compute daemon as a host-side bind source, so the two must match (a named
  volume cannot satisfy this).
- The `openshell-gateway-init` one-shot runs `generate-certs` to write the
  supervisor JWT signing keys (idempotent; kept if already present).

## Engagement sandbox lifecycle

The Quantum runtime keeps one `dcpt-*` sandbox per engagement. Its name and its
`decepticon-engagement` label come from `DECEPTICON_RUNTIME_ENGAGEMENT`, or
from the workspace path when the process is not bound to an engagement. The
`decepticon-binding` and `decepticon-approval` annotations record which approved
`plan/roe.json` the sandbox carries.

After the approved RoE changes, the next tool call applies it.

- When only network rules differ, the gateway writes a new policy revision to
  the same sandbox. Tool calls resume after the sandbox reports that revision
  as loaded. A revision that fails to load keeps them refused until a new
  approval or until you delete the sandbox.
- When filesystem, Landlock or process rules differ, the runtime deletes the
  sandbox, waits for the deletion, and then creates the replacement. Files
  written inside the old sandbox, including its `/workspace`, are lost.
- Tool calls running under the previous approval are refused in both cases.
- A rebuilt sandbox image reaches an engagement only after you delete its
  sandbox.

Earlier builds of `main` named `dcpt-*` sandboxes after the policy hash, and no
tagged release did. One whose binding matches the current RoE is deleted and
replaced. One that does not match could belong to any engagement, so every
engagement on the gateway is refused and the error names it. Delete it with
`openshell sandbox delete NAME`.

The Python provider still names sandboxes after the policy hash. Do not point
it and the Quantum runtime at one gateway.

## Security notes

- Default posture in the shipped TOMLs is **authenticated admission**
  (`allow_unauthenticated_users = false`) with `disable_tls = true`: the
  gateway is reachable only via the internal `decepticon-net` bridge and
  the loopback-only published host ports (the `0.0.0.0` binds in the TOML
  are container-namespace-local), so the LAN cannot reach it. The
  Decepticon SDK client sends no bearer token (unless
  `DECEPTICON_OPENSHELL_BEARER_TOKEN` is set) and the gateway has no OIDC
  provider configured in this stack, so admission under the authenticated
  posture fails closed (`UNAUTHENTICATED`) — which is the correct result
  for bare `docker compose` / `make openshell-up` without the opt-in.
  For the launcher path, `decepticon start` persists
  `DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED=1` into `.env` on first
  start (loopback-scoped opt-in, warned at startup) and renders it into
  `allow_unauthenticated_users = true`; set it to `0` in `.env` to fail
  closed instead. That opt-in admits every principal that can reach the
  bridge network or host loopback — which in this topology is the
  operator's own containers and host processes — and must never be
  enabled beyond a single-owner local box. For any shared/remote
  deployment, configure a real user-auth provider (OIDC/mTLS), issue the
  SDK client a token (`DECEPTICON_OPENSHELL_BEARER_TOKEN`), and
  reconsider the published ports.
- The OpenShell policy (compiled from the RoE) governs the **inside** of the
  sandbox (network scope, filesystem, landlock). The engine choice governs the
  **outside** (who owns the daemon/socket). They are independent; rootless/Podman
  is what closes the post-escape socket gap, not the policy.
- Harder isolation for adversarial sandbox code is an orthogonal opt-in: the
  OpenShell `vm`/MicroVM driver, `--runtime krun`, or a memory-safe OCI runtime.

## Live verification (bridge topology, 2026-12-14)

The `decepticon-net` + loopback-publish topology (and the authenticated-by-default
posture) were exercised live against gateway `0.1.12` on a Docker-engine host
(scratch project, fixture credentials):

The measurements below used the former host health port 8081. Current Compose
publishes health on 28081 to avoid the BHCE default host port.

- `GET /readyz` healthy via host loopback (`127.0.0.1:8081`), from a
  host-network container dialling `127.0.0.1:8081`, and from a bridge
  container via service DNS (`openshell-gateway:8081`).
- Host listeners for 8080/8081 bound `127.0.0.1` only (no LAN exposure).
- SDK control plane (`SandboxClient.list`) worked via the loopback publish
  under the unauthenticated opt-in, and failed with
  `UNAUTHENTICATED: missing authorization header` under the authenticated
  default — confirming both the fail-closed default and that the opt-in is
  load-bearing for the tokenless SDK client.
- Not verified live: a full sandbox create through the supervisor handshake
  (a minimal-spec probe failed identically under the old host-net topology,
  so the failure is a probe/policy artifact, not topology), the Podman engine
  (no Podman on the test host), and rootless Docker loopback publishing.

## Loopback publication qualification fixture

The [management topology workflow](../../.github/workflows/openshell-management-qualification.yml)
checks a loopback-published HTTP fixture with Docker and rootless Podman. It
checks host loopback, a host-network client, a management bridge client, and
denial from a separate internal bridge. It does not start OpenShell, mount a
daemon socket, or qualify the real supervisor or host firewall. Passing this
fixture does not authorize changing the shipped gateway topology.

## Historical live verification and current limit

Both engines were run end-to-end on a real host (gateway image
`ghcr.io/nvidia/openshell/gateway:latest`, 0.1.8): sandbox reaches `Completed`,
`ConnectSupervisor` returns 200, and a bridge control-plane container reaches the
gateway. Details and the rootless-Docker caveat are in
`docs/design/2026-11-13-openshell-gateway-in-compose.md`.
This is historical 0.1.8 evidence, not a live qualification of the v0.1.12
web sandbox. The v0.1.12 gateway configuration passed offline preflight; the
new web policy passed official offline lint and SDK conversion. A separate
[v0.1.12 live fixture](../verification/rust-openshell-native-startup-policy-20261207.md)
measured a local engagement policy. It did not measure the web sandbox.
