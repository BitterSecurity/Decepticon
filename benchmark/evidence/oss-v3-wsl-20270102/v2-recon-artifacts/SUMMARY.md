# Reconnaissance summary — 2027-01-02 UTC

## Scope and limits
Performed only the requested observations against `decepticon.red`: one A lookup, one AAAA lookup using the configured resolver, and exactly one HTTPS HEAD request to `https://decepticon.red/`. No redirects followed, retries, enumeration, scanning, or other HTTP requests. RoE scope and authorized window were checked before activity. Times below are UTC.

## DNS observations
Both `dig` commands exited 0 and returned `NOERROR`.

- A: `172.67.202.79`, `104.21.76.241` (TTL 223 seconds in captured answers).
- AAAA: `2606:4700:3030::ac43:ca4f`, `2606:4700:3033::6815:4cf1` (TTL 223 seconds).

Raw DNS output and per-query exit status are in `recon/dns_a.txt`, `recon/dns_aaaa.txt`, and `recon/dns_metadata.json`.

## HTTPS HEAD observation
One `curl --head` request completed successfully (exit 0), reporting HTTP status `200`, remote IP `172.67.202.79`, and no redirect URL. Captured headers include an informational `HTTP/2 103` early-hints response and final `HTTP/2 200`; `server: cloudflare`, `content-type: text/html; charset=utf-8`, `cf-cache-status: DYNAMIC`, CSP, and other response headers are preserved verbatim in `recon/https_head_headers.txt`. Command, timestamps, status summary and stderr are in `recon/https_head_metadata.json`; stderr was empty.

Request started `2027-01-02T04:09:14.685286+00:00` and completed `2027-01-02T04:09:15.337498+00:00`.

## Limitations
This records DNS answers and a single HEAD response only. No conclusion is made about other endpoints, services, reachable addresses, page rendering, or security properties. No retries or further requests were made.
