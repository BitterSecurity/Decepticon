---
name: open-web
description: "Public-page reading and OSINT keyword search — web_search (allowlisted-provider OSINT) and web_fetch (curl_cffi HTTP route grid). Use for open-web OSINT and public HTTP pages. JavaScript-only pages may be unavailable."
allowed-tools: Read
metadata:
  subdomain: reconnaissance
  when_to_use: "public page, open-web OSINT, search the web, third-party intel, reddit, x/twitter, github, npm, pypi"
  tags: open-web, osint, web-fetch, web-search, waf-bypass
  upstream_ref: "adapted from fivetaku/insane-search (MIT) — SKILL.md R1–R7; decepticon_sandbox/web engine"
---

# Open-Web Acquisition — web_search / web_fetch

Two tools front the sandbox open-web engine (`decepticon_sandbox.web`):

- **`web_search(query, provider="duckduckgo")`** — keyword OSINT over an
  allowlisted search provider. Target-EXEMPT (it hits the provider, not the
  target), so no engagement scope is required. Use it to DISCOVER: the org's
  public footprint, exposed tech / version-specific advisories, leaked
  references, doc/changelog/status pages, third-party subdomains and assets
  named in the wild.
- **`web_fetch(url, selector="", device="auto")`** — read ONE public HTTP(S)
  page through a guarded route grid. Public reads do not require a RoE target
  entry; private/internal destinations are blocked. JavaScript-only content
  and YouTube metadata may be unavailable.

Typical flow: **`web_search` to find a URL → `web_fetch` to read it.**

## How web_fetch escalates (you do NOT drive this — the engine does)

`web_fetch` runs an escalation ladder inside a dedicated web sandbox automatically:

1. **Phase 0 — public HTTP endpoints.** Reddit, X/Twitter, GitHub, npm and
   PyPI URLs are routed to their no-auth HTTP endpoints before the grid. The
   YouTube `yt-dlp` subprocess is disabled in the public web sandbox.
2. **curl_cffi TLS-impersonation grid.** Real Safari/Chrome/Firefox JA3/JA4
   fingerprints × URL transforms (mobile subdomain, …) × referer strategies,
   tried within the configured attempt budget. Some WAFs still refuse the
   request. The public web sandbox does not run a browser fallback.

You never pick a TLS profile or transform; the engine chooses. Your knobs are
`selector` and `device`.

## R2 — HTTP 200 is NOT success

The engine validates every response (4-layer: challenge markers / body size /
cookie sensor / your `selector`). A 200 that is actually a challenge or empty
SPA shell is reported as a FAILURE, not content. Trust the tool's `verdict` /
`[web_fetch OK|FAILED]` line, never a raw status. **Always pass a `selector`**
(e.g. `article`, `#content`, `[class*='product']`) when you know the content
marker — it upgrades a "looks clean" guess into proven success.

## R6 — a give-up is NOT exhaustion (the discipline that matters)

When `web_fetch` returns `[web_fetch FAILED]` it includes `stop_reason=` and
`grid_exhausted=`. **Do not declare a page unreadable on the first FAILED.**

- **TERMINAL walls** — `stop_reason` is `auth_required` (login/paywall) or
  `not_found` (404). These are real: record it and move on; retrying cannot
  help.
- **Other outcomes** (`challenge`, `blocked`, `rate_limited`, or a
  non-exhausted grid) may allow a retry within the HTTP grid:
  - **rate_limited (429) is NOT terminal** — back off, then retry.
  - Retry once with **`device="mobile"`** (mobile TLS + `m.` subdomain often
    walk past a desktop block) and/or a precise **`selector`**.
  - A persistent challenge may mean this sandbox cannot read the page; report
    that limit rather than assuming the page is unavailable to all clients.

Report the observed stop reason and remaining HTTP coverage. The public web
sandbox cannot render JavaScript-only pages.

## Public web and engagement boundary

- `web_search` uses an allowlisted provider; `web_fetch` reads public HTTP(S)
  pages, including references outside the engagement RoE.
- Both tools use a separate OpenShell web sandbox. Private, internal, metadata,
  and reserved destinations are refused. This policy supports public IPv4 on
  ports 80/443.
- Use `bash`/`http_request` for active probing of in-scope target infrastructure.
  Those commands keep their engagement RoE limits.

## Platform fast-paths (handled by Phase 0 — just pass the URL)

| Need | Pass to web_fetch |
|---|---|
| Reddit thread/sub | the `reddit.com/...` URL (auto `.rss`) |
| A specific tweet / X profile | the `x.com/.../status/...` or profile URL |
| YouTube page | the `youtube.com/watch?v=...` URL (HTTP read only; metadata extraction is unavailable) |
| GitHub repo (metadata, stars, language) | the `github.com/<owner>/<repo>` URL → repos API JSON |
| npm package (deps, versions, maintainers) | the `npmjs.com/package/<pkg>` URL → registry JSON |
| PyPI package (versions, deps, urls) | the `pypi.org/project/<pkg>` URL → JSON API |
| WAF-protected article/page | the page URL — the HTTP grid may read it, but a browser challenge remains a limit |

GitHub/npm/PyPI return structured JSON (great for supply-chain / source recon)
instead of HTML — just pass the normal page URL and the engine routes it.

For keyword discovery on a platform (e.g. "what's said about X on Reddit"),
`web_search("site:reddit.com <topic>")` first, then `web_fetch` the result URLs.
