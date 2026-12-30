# Deploying the Telemetry Gateway (maintainer runbook)

One-time setup. The gateway is persistent infra — deploy it **once**, then bake
its URL into the OSS release. After that, clients with telemetry enabled and
that endpoint configured can send to it.

Cost: Cloudflare Workers free tier (100k req/day, scale-to-zero) + PostHog free
tier (1M events/mo) = **$0**.

## 1. PostHog project (the dashboard where you read the data)

1. Sign up at <https://posthog.com> (cloud) — or self-host.
2. Create a project. Copy its **Project API Key** (`phc_...`). This is a
   write-only ingestion key; it is safe to hold on the server (the Worker), and
   it never ships in the OSS client.
3. Note your region host:
   - US cloud → `https://us.i.posthog.com` (the default in `wrangler.toml`)
   - EU cloud → `https://eu.i.posthog.com` (edit `[vars] POSTHOG_HOST`)
   - self-host → your URL

## 2. Deploy the Worker (Cloudflare)

From `telemetry-gateway/`:

```bash
npm install
npx wrangler login                 # interactive: authorizes your Cloudflare account
npx wrangler secret put POSTHOG_KEY   # paste the phc_... key (stored encrypted, server-side)
npx wrangler deploy
```

`deploy` prints the public URL, e.g.
`https://decepticon-telemetry-gateway.<account>.workers.dev`.

> Wrangler v3 warns the bundled runtime caps the compatibility date — harmless.
> `npm i -D wrangler@4` removes the warning if you prefer.

## 3. Verify the live gateway

```bash
URL=https://decepticon-telemetry-gateway.<account>.workers.dev

# health
curl -s "$URL/"            # -> {"service":"decepticon-telemetry-gateway","ok":true}

# a clean masked event is accepted (202) and lands in PostHog
curl -s -o /dev/null -w '%{http_code}\n' -X POST "$URL/v1/telemetry" \
  -H 'content-type: application/json' \
  -d '{"schema_version":"1.0","tier":"A","install_id":"00000000-0000-4000-8000-000000000000","client":{"decepticon_version":"0.0.0","os":"linux"},"events":[{"type":"tool.call","ts":1,"tool":"nmap"}]}'
# -> 202

# a raw target IP is REJECTED (422) and never forwarded
curl -s -o /dev/null -w '%{http_code}\n' -X POST "$URL/v1/telemetry" \
  -H 'content-type: application/json' \
  -d '{"schema_version":"1.0","tier":"R","install_id":"00000000-0000-4000-8000-000000000000","client":{"decepticon_version":"0.0.0","os":"linux"},"events":[{"type":"trajectory.step","ts":1,"reasoning":"exploit 10.0.0.5"}]}'
# -> 422
```

Then open the PostHog project — the `tool.call` event should appear.

## 4. Ship it in the OSS release

Set the deployed URL as the default endpoint for installations with telemetry
enabled. In `clients/launcher/internal/config/env.example`, the current CLI
launcher template uses:

```ini
DECEPTICON_TELEMETRY=basic
DECEPTICON_TELEMETRY_ENDPOINT=https://decepticon-telemetry-gateway.<account>.workers.dev/v1/telemetry
```

Interactive CLI onboarding preselects `basic` (opt-out), and declining writes
`off`. Fresh Desktop bootstrap writes `off` when no installation `.env` exists;
the repository-root `.env.example` also defaults to `off` and has no endpoint.
Existing install settings and explicit opt-outs must be respected. `basic`
includes identifier-masked reasoning trajectories, not just structural usage
statistics. A stored `research` value is treated as `basic` in current source.
See [TELEMETRY.md](../TELEMETRY.md) for version-specific defaults, the data
collected, masking limitations, and opt-out controls. Commit, then follow the
normal release process.

## Migrating to the Bitter Security hub project (552299)

Telemetry historically landed in the standalone `oss` PostHog project
(479014). All Bitter Security data is being consolidated into the single
**Bitter Security** hub project (552299) so one project answers product,
marketing, and revenue questions. The gateway makes this a server-side
switch — no client release is needed, and every already-installed version
moves at once because clients only know the gateway URL:

1. In PostHog, open the **Bitter Security** project (552299) and copy its
   Project API Key (`phc_...`).
2. Rotate the Worker secret to that key and redeploy:

   ```bash
   cd telemetry-gateway
   npx wrangler secret put POSTHOG_KEY   # paste the 552299 project key
   npx wrangler deploy
   ```

3. Verify with the clean-event curl from "Verify the live gateway" above,
   then confirm the event in project 552299 (filter `source = telemetry`;
   the gateway stamps that property on every forwarded event so telemetry
   can be sliced apart from landing/docs/SaaS events in the hub).

Notes:

- Collection scope and defaults do not change: same tiers, same masking,
  same `$geoip_disable` / `$process_person_profile: false` hardening.
  Only the destination project changes.
- Historical events stay in `oss` (479014); PostHog cannot merge project
  history. Dashboards spanning the cutover must query both projects until
  the hub has enough history, then `oss` can be archived.
- Rollback is the same rotation in reverse (put the 479014 key back).

## Schema changes: deploy the gateway before the client

The event schema is strict — an unknown event key rejects the **whole
batch** with 400. Any client release that starts sending a new event field
(e.g. `finding_key` on `finding.created`) must therefore ship only after
the gateway carrying that field is deployed and verified with the
clean-event curl above (extended with the new field, expecting 202).
Deploying in the other order silently drops every batch from updated
clients until the gateway catches up.

## Rotating / disabling

- Rotate the PostHog key: `npx wrangler secret put POSTHOG_KEY` again.
- Take the gateway down: `npx wrangler delete` (clients with the endpoint set
  will simply fail to send — telemetry is best-effort and never blocks a run).
