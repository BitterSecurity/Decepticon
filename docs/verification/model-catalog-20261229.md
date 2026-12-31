# Public model catalog review — 2026-12-29

The OSS catalog has 220 public entries after this update. The upstream LiteLLM
map snapshot is BerriAI/litellm@2bf0b12890a7575e12f68eee7929be246f99a05e,
model_prices_and_context_window.json, SHA-256
9ad832f77e94c63de6b776f927f04277b23ea3cb7873d8d0f954b9defd2432af.
The snapshot contains 7,940 map keys. The upstream review report records 102
exact provider-matched catalog routes and 291 unlisted upstream candidate keys.
The other 118 catalog routes use aliases, reseller endpoints or local policy
that cannot inherit a different provider's cost safely. These counts are
review coverage, not proof that every upstream model works.

Follow-up (2026-12-30): the same immutable map reports 10 provider-matched
routes whose `deprecation_date` is now due, including `openai/gpt-5-nano`, and
two whose dates are within 30 days (`mistral/codestral-latest` and
`anthropic/claude-opus-4-5`).
The audit now surfaces due dates and a separate 30-day advance review list
as explicit signals even when the LiteLLM map bytes are unchanged. The lists
are not proof that every listed
provider endpoint has shut down; route removal and replacement need provider
confirmation and separate tests. OpenAI's own [GPT-5 nano page](https://developers.openai.com/api/docs/models/gpt-5-nano)
marks its direct API model shut down and recommends GPT-6 Luna.
The OSS proxy and terminal picker therefore remove the direct `openai/gpt-5-nano`
route, and the `openai/gpt-5.4` fallback targets the already registered Luna
route. The old public catalog record remains for source and deprecation review;
Azure and GitHub deployments with a similar name are separate provider contracts.
No paid OpenAI completion is claimed for this route change.

Cerebras follow-up (2026-12-30): [Cerebras deprecations](https://inference-docs.cerebras.ai/support/deprecation)
retire `llama3.1-8b` and recommend GPT OSS 120B. Its [Shared model catalog](https://inference-docs.cerebras.ai/models/overview)
lists `gpt-oss-120b`, and the [tool calling matrix](https://inference-docs.cerebras.ai/capabilities/tool-use)
supports agent tool calls. [Current provider pricing](https://www.cerebras.ai/pricing)
confirms the catalog's $0.35 input and $0.75 output per million tokens.
The OSS proxy and Python/Rust/launcher role mappings use the current model;
the old route is retained only as a historical catalog record for audit.
No credentialed Cerebras response or release install is claimed.

Provider-confirmed changes:

| Routes | Source and decision |
| --- | --- |
| OpenAI GPT-5.6 Terra and Luna | [Terra](https://developers.openai.com/api/docs/models/gpt-5.6-terra) and [Luna](https://developers.openai.com/api/docs/models/gpt-5.6-luna): correct base/cache prices and long-context rates. |
| OpenAI GPT-6.1 Terra | [OpenAI model page](https://developers.openai.com/api/docs/models/gpt-6.1-terra) lists 1,050,000 context and 128,000 output; the LiteLLM map specifies 922,000 maximum input, correcting the prior context-as-input value. |
| OpenAI GPT-6.2 Sol, GPT-6.2 Astra, GPT-6.3 Astra | [Sol](https://developers.openai.com/api/docs/models/gpt-6.2-sol), [Astra 6.2](https://developers.openai.com/api/docs/models/gpt-6.2-astra), [Astra 6.3](https://developers.openai.com/api/docs/models/gpt-6.3-astra): add current public API identities, prices and 922K input / 128K output limits. Credential-gated optional routes until pinned proxy live qualification. |
| Claude Sonnet 5.5, Sonnet 5.6, Opus 5.6 | [Sonnet 5.5](https://platform.claude.com/docs/en/models/sonnet-5-5/overview) cache-read correction; [Sonnet 5.6](https://platform.claude.com/docs/en/models/sonnet-5-6/overview) and [Opus 5.6](https://platform.claude.com/docs/en/models/opus-5-6/overview) optional routes. Their [migration guidance](https://platform.claude.com/docs/en/models/opus-5-6/migration-guide) includes thinking and retention changes. |
| Gemini 4 Argon and Carbon | [Google's deprecation list](https://ai.google.dev/gemini-api/docs/deprecations) moves Argon calls to Carbon at Carbon rates on December 15. Keep the legacy route optional with corrected cost, remove it from the default active list, and register Carbon. [Google pricing](https://aistudio.google.com/docs/pricing#gemini-4-carbon) confirms the rates. |
| Claude Fable 5.2 | [Anthropic model page](https://platform.claude.com/docs/en/models/fable-5-2/overview) confirms model ID, rates and required 30-day retention; register as optional only. |
| Mistral 5 Flash and Nano | [Mistral public preview notes](https://docs.mistral.ai/resources/release-notes/2026-12-17-mistral-5-nano-and-flash-public-preview) confirm IDs, prices and 1M context; register as optional only. |
| Gemini 4 Neon and Helium | [Google pricing](https://aistudio.google.com/docs/pricing) confirms their API identities and base/cache/output rates; add optional routes pending live access checks. |
| Mistral Large 4 | [Mistral pricing](https://docs.mistral.ai/inference/pricing) lists $0.70 input / $0.07 cached / $2.10 output per million; remove expired preview-promotion metadata. The moving mistral-large-latest alias is left untouched because its target was not independently established. |
| Groq GPT-OSS 20B and 120B | [20B](https://console.groq.com/docs/model/openai/gpt-oss-20b) and [120B](https://console.groq.com/docs/model/openai/gpt-oss-120b) provider prices replace old values. |
| Together GLM-5.3 and DeepInfra GLM-5.3 Flash | [Together's model table](https://docs.together.ai/docs/serverless/models) and [DeepInfra's API announcement](https://deepinfra.com/blog/glm-5-3-flash-deepinfra) replace older rates. |

Sixty numeric token-cost strings across 40 public records are normalized to
JSON numbers. The generator rejects string, boolean, negative or non-finite
token costs. This prevents type-dependent price handling in generated proxy
configuration.

Automation: the daily/manual Shared model catalog workflow retrieves a
specific LiteLLM Git commit, compares only provider-matched routes, and opens a
protected review PR when relevant fields or new candidate IDs change. Upstream
deprecation dates can also trigger a review 30 days before and on their due day
without a map edit.
LiteLLM also fetches its map at proxy startup per its
[cost map documentation](https://docs.litellm.ai/docs/proxy/model_cost_map).
Decepticon's explicit model_info and route admission still need source review;
the report never changes runtime billing or availability by itself.

Local verification: generator --check, catalog tests, workflow YAML parse,
generated route inventory and numeric-cost audit. No paid provider credentials
were used. Optional new routes are not claimed as live API verified, and this
review is not an RC install or release qualification.
