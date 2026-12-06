# Public web search and fetch

`web_search` discovers public pages through an allowlisted provider.
`web_fetch` reads a public HTTP(S) page, following redirects and trying alternate
fetch routes when a site serves a challenge. Both tools work independently of
an engagement's RoE. A result URL is a lead to inspect, not permission to run
engagement commands against that host.

| Tool | Use |
| --- | --- |
| `web_search(query, provider="duckduckgo")` | Return ranked URLs, titles, and snippets from an allowlisted provider. |
| `web_fetch(url, selector="", device="auto")` | Read one public HTTP(S) URL and validate the returned content. |

The management process invokes a fixed `decepticon_sandbox.web` command in a
**dedicated OpenShell web sandbox**. The agent does not receive a shell in that
sandbox. Its policy permits public IPv4 destinations on ports 80 and 443; the
fixed web command sends GET requests. Private, loopback, link-local, cloud metadata, carrier NAT, and
reserved IPv4 ranges are excluded; literal internal URLs are also refused by
the web engine. Each redirect passes the engine's SSRF check, and OpenShell
enforces the destination policy on the resulting connection. The engagement
command sandbox keeps its separate RoE policy and gains no public-web egress.

The engine resolves arbitrary public hostnames through one fixed DNS-over-HTTPS
resolver, rejects private answers, and binds requests to checked public IPv4
addresses. The web sandbox does not mount the engagement workspace or read `plan/roe.json`.
The provider list remains closed and both tool outputs remain quarantined as
untrusted content. This policy supports IPv4 destinations only; IPv6-only sites
and ports other than 80/443 are unavailable. An OpenShell gateway is required.

For a fetch, the engine probes with curl impersonation, validates content beyond
the HTTP status, and tries a WAF-informed route grid. It binds each HTTP request
to the address checked by its SSRF guard and ignores environment HTTP proxies.
The public web sandbox does not run browser or yt-dlp fallback because those
processes can make requests that the engine cannot inspect before connecting.
JavaScript-only pages and YouTube metadata may therefore be unavailable. Pass a
CSS `selector` when the site has a known content element. The engine records
attempts in its trace. It never hardcodes a target site; the `bias_check` gate
checks that rule.

See [ADR-0020](../adr/0020-public-web-openshell-boundary.md) for the current
network decision. [ADR-0010](../adr/0010-open-web-acquisition.md) records the
original fetch-engine choice and its superseded RoE dispatch design.
