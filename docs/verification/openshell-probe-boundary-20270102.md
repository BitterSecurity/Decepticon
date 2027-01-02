# OpenShell probe boundary

Measured on 2027-01-02 for [ADR-0025](../adr/0025-observe-http-evidence-in-the-runtime.md).

- **Run:** [53230218878](https://github.com/BitterSecurity/Decepticon/actions/runs/53230218878) at `b3ac5897`
- **Host:** GitHub `ubuntu-24.04`, rootful Docker
- **OpenShell:** 0.1.15, gateway image `decepticon-openshell-gateway:3.0.0`
- **Sandbox image:** `python:3.12-slim-bookworm`, not the Decepticon image
- **Script:** `tests/ci/verify_openshell_probe_boundary.py`

All eight checks passed. Targets were two local echo servers, one in scope and
one not. Each returned the exact request bytes it had read.

## What reaches the target

"Current" is the endpoint shape that the RoE compiler emits. "Passthrough" has
the same destinations with `tls: skip` and no `protocol`. A hostname and an
address range behaved the same.

| Request | Current | Passthrough |
| --- | --- | --- |
| Plain path | Unchanged | Unchanged |
| `/a/../b` | Target receives `/b` | Unchanged |
| `/a%2Fb` | Closed with no response; target not reached | Unchanged |
| `Connection: x-hop` with `X-Hop` | Both headers removed | Unchanged |
| `Host` of another site | `403` from OpenShell; target not reached | Unchanged |
| HTTPS, self-signed certificate | TLS ended by OpenShell, then closed with no response | Target's own certificate; unchanged |

Response heads arrived unchanged in every passthrough case.

## Boundary

| Question | Result |
| --- | --- |
| What does a refused destination look like? | `connect` fails with `EACCES`; no bytes; the other server saw no connection |
| Can another program in the sandbox connect? | No. Perl was refused where the allowed binary connected. The same Perl command worked in a sandbox that allows any binary |
| Can one sandbox reach another? | No address exists to try. Each workload container has network mode `none` and only `lo` |
| Startup, image already present | 0.4 to 1.1 s |
| Idle memory | About 21 MiB: 6 MiB workload and 15 MiB supervisor |

## Effect on current engagements

The left column above is the policy that engagement sandboxes used up to v3.0.0,
so this also applies to the agent's own tools:

- Path traversal payloads can be normalized before they reach the target.
- Paths with `%2F` never arrive.
- Virtual host discovery sees `403` responses that OpenShell wrote.
- HTTPS targets whose certificate the proxy does not trust cannot be tested.

The agent can read each of these as a negative result from the target.
[#2452](https://github.com/BitterSecurity/Decepticon/issues/2452) tracks this.
ADR-0025 does not change the engagement policy.

Since [ADR-0026](../adr/0026-pass-address-scopes-through-openshell-unread.md),
targets approved by address pass through unchanged. Targets approved by hostname
are still inspected. The fixture checks policies from the RoE compiler:

- An approved address receives every test request unchanged.
- An approved hostname refuses another `Host`, also when the scope approves its
  address as well.
- A scope with only the hostname refuses connections to its address.
- A running sandbox takes the new policy in place. Its address requests then
  arrive unchanged, and its hostname stays enforced. The fixture updates it with
  `openshell policy set`, not with Decepticon's own reconciliation.

## Scopes with several IP ranges

Before #2456, the RoE compiler emitted one endpoint per range. The gateway
refused that policy because the endpoints list different `allowed_ips`
([run 53231756471](https://github.com/BitterSecurity/Decepticon/actions/runs/53231756471)).
The compiler now puts every address and range in one endpoint. The fixture
compiles a scope with two ranges, an address inside one of them and the target.
It checks that the target answers and that the second server is not reached.

## Not covered

These results hold for the setup above only. The out-of-scope check covers
destination addresses. It does not show that a hostname scope keeps out other
sites on the same address: pass-through does not compare `Host` or the TLS server
name, and the check that ADR-0025 requires of the probe is not built yet.

Podman, rootless Docker, Kubernetes, IPv6, the Decepticon sandbox image, a
trusted public certificate, memory under load and a policy change during a run.
