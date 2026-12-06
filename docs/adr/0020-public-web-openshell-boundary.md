# 0020. Isolate public web tools from engagement egress

- **Status:** Proposed
- **Date:** 2026-12-06
- **Related:** [ADR-0010](0010-open-web-acquisition.md), [PR #1233](https://github.com/BitterSecurity/Decepticon/pull/1233)

## Context

The agent must search and read ordinary public web pages while an engagement's
shell and other network tools remain constrained by its RoE. The previous
`web_fetch` wrapper executed inside the engagement sandbox and applied RoE to
each page, so an unrelated public reference could not be read. Adding public
web destinations to that sandbox's OpenShell policy would also grant its agent
shell the same egress.

## Decision

The management process runs `web_search` and `web_fetch` through the OpenShell
SDK in a separate web sandbox. It creates that sandbox with a fixed policy and
executes only the web engine with a fixed argument vector; the agent cannot
submit a shell command to this path. The web sandbox receives no engagement
workspace mount or RoE file. Its name and admission binding include its policy
hash, and the SDK's effective policy and runtime identity are checked before
and after execution.

The policy has a hostless public IPv4 endpoint and an exact endpoint for the
fixed DNS-over-HTTPS resolver. Both allow TCP ports 80 and 443 with TLS passed
through to the client. OpenShell does not inspect HTTP methods in this mode;
the fixed web command issues GET requests. The address list excludes private,
loopback, link-local, metadata, carrier NAT, documentation, benchmark, multicast, and
reserved ranges. It is scoped to the web engine's Python executable. The
application checks URL scheme and DoH answers before each HTTP request and
redirect, then pins curl to the checked public IPv4 address with environment
proxies disabled. Hostless endpoints are not eligible for OpenShell policy DNS
in v0.1.11, so the exact DoH endpoint supplies name resolution. OpenShell
constrains external connections, while sandbox-local loopback bypasses its
network policy; the URL check therefore rejects loopback aliases before
dispatch. Browser and yt-dlp fallback are disabled in this sandbox because
their internal requests cannot yet be checked before connecting. Search
providers remain allowlisted, and tool output remains untrusted.

The engagement sandbox policy contains only approved RoE destinations. Its
former `osint_allowance` section is removed, changing the policy hash so an old
sandbox cannot be reused as a current engagement binding.

## Consequences and limits

- Ordinary public web reading works without a target RoE entry; engagement
  commands still have only their RoE egress.
- OpenShell gateway and sandbox images must use the matching v0.1.11 release.
  The compose and launcher configuration use Quay images and the Python SDK
  requires v0.1.11. The old GHCR `latest` image no longer tracks releases.
- The explicit network policy supports IPv4 and ports 80/443. IPv6-only sites
  and arbitrary ports are unavailable. The policy enforces destination access;
  the fixed web command owns the GET-only request contract.
- JavaScript-only pages and YouTube metadata extraction may be unavailable
  until browser and yt-dlp traffic have a verified request boundary.
- Offline policy lint and SDK conversion validate syntax and policy wiring;
  live kernel admission and egress behavior still require a working gateway
  host. [Local verification](../verification/python-sandbox-web-redirect-scope-20261205.md)
  records what was actually exercised.

The [OpenShell v0.1.11 policy schema](https://docs.nvidia.com/openshell/v0.1.11/how-it-works/policies/schema)
requires `allowed_ips` for hostless endpoints. Its
[network rules](https://docs.nvidia.com/openshell/v0.1.11/how-it-works/policies/network-rules)
describe binary-scoped enforcement; the
[registry move](https://docs.nvidia.com/openshell/v0.1.11/upgrade/registry-move)
explains the Quay image change.
The [v0.1.11 policy DNS implementation](https://github.com/NVIDIA/OpenShell/blob/v0.1.11/crates/openshell-supervisor-network/src/policy_dns/mod.rs)
excludes hostless endpoints from hostname eligibility; the limitation is also
reported in [OpenShell issue #3856](https://github.com/NVIDIA/OpenShell/issues/3856).
The fixed resolver uses Cloudflare's documented
[DoH JSON GET endpoint](https://developers.cloudflare.com/1.1.1.1/encryption/dns-over-https/make-api-requests/).
