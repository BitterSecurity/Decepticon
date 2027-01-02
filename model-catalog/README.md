# Shared public model catalog

`catalog.json` is the single public data authority for Decepticon OSS and SaaS:
model identity, LiteLLM upstream routing, public capabilities/cost metadata and
optional picker labels/reasoning choices. Add a public model here once. Never
copy a SaaS model inventory into a product runtime by hand.

The 2026-12-29 review contains 220 public records. Provider-specific route and
price overrides remain explicit. See the dated verification document for the
sources and measured scope. New metadata fields require local generator review.

Run `uv run model-catalog/generate.py`, then
`uv run model-catalog/generate.py --check`,
`uv run model-catalog/test_catalog.py` and
`uv run model-catalog/test_refresh.py`. To refresh matched costs from a local
LiteLLM map, run `uv run model-catalog/refresh.py --map <map>`. Commit the
source and generated outputs.
The CI drift check rejects edits made only to generated files. No provider network
calls occur during generation or tests. Public metadata retains the existing
baseline, and is not a fresh claim about provider availability or current prices.

The OSS generator combines `catalog.json` with local policy in `overlay.json`.
The overlay owns provider admission, credential references, legacy and private
local routes, settings and compatibility patches. After editing either source,
regenerate all four outputs together.

Keep [schema.py](schema.py) alongside [generate.py](generate.py) when copying
the generator. The schema module validates inputs without importing the CLI
or YAML renderer. Existing readers can still import `Catalog` and `Overlay`
from `generate`.

| Generated file | Reader and purpose |
| --- | --- |
| `config/litellm.yaml` | LiteLLM reads baseline routes and settings. |
| `config/litellm_prod_catalog.json` | `current_model_routes` enables optional routes when required credentials exist. |
| `clients/tui/src/commands/currentProdModels.ts` | The TUI model picker reads model groups and aliases. |
| `clients/tui/src/commands/configuredModelRoutes.ts` | The TUI checks which environment names each route requires. This file lists names only. |

The Go and Rust copies of `role_model_catalog.json` are maintained separately
from these outputs. The [launcher parity test](../clients/launcher/internal/config/role_coverage_test.go)
compares the embedded Go data with the Rust copy. Run it alongside the
generator check when changing catalog ownership.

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
routes and metadata stay a reviewed snapshot. `generate.py` never fetches.
The daily/manual Shared model catalog workflow fetches an immutable upstream
map revision, then runs `uv run model-catalog/refresh.py --map <map>`.
Refresh updates cost and token-limit fields on existing public records only
when the LiteLLM key is a direct provider match and the record already stores
that field. It leaves `mode`, capability flags, routing
params, picker labels, overlay admission and local `pricing_*` notes unchanged.
A record with a non-LiteLLM `pricing_source` keeps its cost fields. Reseller
keys are not copied onto a different provider. An `xai/` cost-map entry is not
treated as proof that a `grok-sub/` route is accepted, and refresh never writes
`grok-sub/` records.

If LiteLLM is unreachable or the map is invalid, refresh keeps the last known
`catalog.json` and generated outputs. After a successful catalog write it runs
`generate.py`. If generation fails, it restores the previous catalog and
generated files. Local generation, verification and restore failures exit nonzero
so that a failed refresh cannot be recorded as a successful review.

Refresh and review reject duplicate JSON keys, non-finite numbers and maps
with no direct provider matches. Matched review fields are checked before
writing prices or limits. A rejected map leaves the previous review in place.
This does not establish that a map containing some matches is complete.

The workflow uses `--require-map` to fail visibly on unavailable or invalid
input. Local refresh keeps its offline fallback by default. The workflow token
needs permission to create pull requests under both repository and organization
policy. If creation fails after a push, the job fails and records the branch
in its summary. Check for an existing review before retrying. A pushed branch
alone does not update the main catalog.

The same workflow writes `upstream-review.json` and requests a review PR
when the review report, catalog or generated outputs change. The report lists
upcoming and past-due deprecation dates even when the upstream map has not
changed. These dates are review signals: check each provider's current
lifecycle documentation before changing a route. New routes and new providers
are not automatically admitted. Review provider docs, lifecycle, proxy
compatibility, generated routes and exact-head CI before merging a proposed
update.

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
