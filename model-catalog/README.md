# Shared public model catalog

`catalog.json` is the single public data authority for Decepticon OSS and SaaS:
model identity, LiteLLM upstream routing, public capabilities/cost metadata and
optional picker labels/reasoning choices. Add a public model here once. Never
copy a SaaS model inventory into a product runtime by hand.

The 2026-12-29 review contains 220 public records. Provider-specific route and
price overrides remain explicit. See the dated verification document for the
sources and measured scope. New metadata fields require local generator review.

Run `uv run model-catalog/generate.py`, then
`uv run model-catalog/generate.py --check` and
`uv run model-catalog/test_catalog.py`. Commit the source and generated outputs.
The CI drift check rejects edits made only to generated files. No provider network
calls occur during generation or tests. Public metadata retains the existing
baseline, and is not a fresh claim about provider availability or current prices.

`overlay.json` holds local credential references, legacy/private local routes,
settings, provider admission and compatibility patches. It generates:

- `config/litellm.yaml`, retaining baseline routes/settings;
- `config/litellm_prod_catalog.json`, containing credential-gated optional routes,
  still enabled by `current_model_routes` only when required credentials exist;
- the CLI's `currentProdModels.ts` catalog, retaining legacy groups/aliases.

A new model for an admitted provider appends automatically. Providers absent from
an output's `providers` map remain disabled. The `exclude` list records baseline
models absent from that particular output; future models need no inventory edit.
Local JSON merge patches retain baseline differences (null removes a shared field).
Review existing overrides when changing a model because explicit local policy wins.
Local OAuth handlers and generic dynamic-provider support remain unchanged.

Do not put tenant routes, subscription auth, platform billing, deployment secrets,
private endpoints or `runyour/` managed inventories into public data. The preexisting
OSS optional `runyour/` routes are retained only in the OSS overlay with environment
references; no additional SaaS-private data is exported. Public routing may use
public provider URLs or symbolic environment references, never resolved secrets.

SaaS consumes a pinned snapshot of this file, verified by immutable OSS commit and
SHA-256. Its local generator is reviewed code, not downloaded/executed by sync.
A scheduled/manual workflow uses public git access and its existing `GITHUB_TOKEN`
to propose updates, with no cross-repository secret and no runtime network fetch.
SaaS overlays retain tenant/BYOK/billing/subscription policy, default new picker
models to no platform-credit eligibility, and require admission of new providers.
Subscription availability is explicitly separate from public API availability.

The two LiteLLM instances remain separate: local OSS proxy and SaaS Cloud Run proxy.
Merging a catalog update does not publish a package or deploy a proxy. An update
requires normal PR review and each product's established release process.

LiteLLM's proxy fetches its latest cost map at startup, but these explicit OSS
routes and metadata are a reviewed snapshot. The daily/manual Shared model catalog
workflow fetches an immutable upstream map revision and opens a review PR when
a directly matched route or candidate inventory changes, or when a matched
model's upstream deprecation date enters a 30-day review window or becomes due.
The report lists upcoming and past-due dates even when the upstream map has not
changed. These dates are review signals:
check each provider's current lifecycle documentation before changing a route.
The upstream review report is not a runtime input. Reseller routes are not matched to a
different provider's price, and neither new routes nor billing overrides are
automatically admitted. Review provider docs, lifecycle, proxy compatibility,
generated routes and exact-head CI before merging a proposed update.
Historical public records can remain in `catalog.json` for source review while
the product overlay excludes a retired route from proxy and terminal outputs.

Tests execute the actual generator CLI with synthetic records in temporary trees:
one admitted-provider addition flows to routes (and SaaS picker), a new provider
remains disabled, manual generated drift fails, and private/duplicate records are
rejected. These are offline fixture scenarios, not provider inference evidence.

## Claude legacy availability review — 2026-10-24

Opus 4.8, 4.7, 4.6, 4.5 and Sonnet 4.6 remain active legacy models in
[Anthropic's lifecycle table](https://platform.claude.com/docs/en/about-claude/model-deprecations).
Their public picker metadata does not grant subscription access. Opus 4.5 uses
the documented `claude-opus-4-5` alias; its pinned API identifier is
`claude-opus-4-5-20251101`. New Opus 4.6/4.5 output limits and public price
metadata come from their [4.6](https://platform.claude.com/docs/en/models/opus-4-6/overview)
and [4.5](https://platform.claude.com/docs/en/models/opus-4-5/overview) references.
Retired models are not reintroduced. Existing Haiku 4.5 admission is preserved.
SaaS must separately admit customer-bound subscription routes and verify routing;
a chat subscription and Console API credentials are distinct funding paths.
