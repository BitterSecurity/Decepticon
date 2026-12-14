# Telemetry Visibility — Design (2026-12-14)

> Goal: make the telemetry we already collect *answerable*. Production data
> (PostHog `oss`, 7 days to 2026-12-14) shows volume without explanation:
> 586 active installs and ~370k events, but the questions a maintainer
> actually asks — why did this install fail, why did this session end, did
> the engagement find anything — cannot be answered from the current schema.

## 0. Principles (unchanged)

1. **Opt-in stays opt-in.** No new tier, no default change. `basic` remains
   structural-only; `research` remains masked-trajectory-only.
2. **Enums and buckets, never free text** (outside the existing research
   trajectory). Every new field below is a closed enum or a coarse bucket.
3. **Masking is untouched.** No new field can carry a target, credential, or
   prompt fragment. Error classification reads the exception *type and
   message shape locally* and emits only a category.
4. **Backward compatible.** New event types and optional fields only.
   `schema_version` stays `1.0`; old clients keep working, new fields are
   absent (not null) when unknown.
5. **Fail-closed stays.** New events pass the same Tier-C scan client-side
   and at the gateway.

## 1. What production data cannot answer today

| Observation (7d) | Missing signal |
|---|---|
| 585 installs emit `llm.call`, only 360 emit `llm.response` (38% vanish; LM Studio placeholder model name is the largest group) | *Why* the model call failed — no `llm.error` event exists; `wrap_model_call` lets the exception propagate unrecorded |
| Sessions are bimodal (265 with <10 events, 255 with 200+) | Why a session ended — no lifecycle events are emitted even though `engagement.start/end` exist in the schema |
| `finding.created` = 79 all-time, severity `none` ×78, `high` ×1 | Placeholder severities ship as real values; absent vs. assessed-none are indistinguishable |
| Human messages arrive in Russian/French/Portuguese/Arabic/Korean… | No language field; localization demand is invisible in `basic` |
| 95% of installs active on one day only (14d) | No session outcome/duration, so "tried once and failed" vs "tried once, succeeded, done" look identical |

## 2. Changes in this PR

### 2.1 `llm.error` — model-call failure category

New Tier-A event emitted by `EventLogMiddleware.wrap_model_call` /
`awrap_model_call` when the handler raises. The exception is re-raised
unchanged; telemetry only observes.

Fields: `model` (slug, as on `llm.call`), `error_category` (closed enum):

`auth` · `rate_limit` · `model_not_found` · `connection` · `timeout` ·
`context_length` · `invalid_request` · `provider_error` · `unknown`

Classification (`sanitizer.classify_llm_error`) is local and shape-only:
exception class name + HTTP status code attribute + a small set of
message-shape keywords. The message itself never leaves the machine.
This directly splits the 38% call/response gap into "fix your config"
(auth / model_not_found / connection — the LM Studio placeholder case)
vs. "provider trouble" (rate_limit / provider_error / timeout).

### 2.2 Session lifecycle — `engagement.start` / `engagement.end`

The sink already groups every event by `session_id`; it now also tracks
per-session first-seen time and event count in-process:

- First event seen for a session → `engagement.start` (session_id only).
- `TelemetrySink.close()` → one `engagement.end` per open session with
  `end_reason=process_exit`, `duration_bucket`
  (`<1m`/`1-5m`/`5-30m`/`30-120m`/`2h+`), and `events_bucket`
  (`<10`/`10-49`/`50-199`/`200-999`/`1000+` — the buckets the bimodal
  session analysis already uses).

`end_reason` is an enum (`completed`/`user_stop`/`error`/`timeout`/
`process_exit`) so callers that *do* know the outcome can pass it via
`sink.record_session_end(session_id, reason)`; the sink's own close path
honestly reports `process_exit` rather than guessing. A crash still loses
the end event — that asymmetry is itself signal (start without end).

### 2.3 Finding quality — placeholder severities stop shipping

`severity`/`confidence`/`phase` values in {`none`, `unknown`, `null`,
`n/a`, `unset`} are dropped in the sanitizer instead of shipping as real
classifications. Absence now means "not assessed", and a real assessed
value is never diluted by placeholders. (Same bug class as the earlier
`str(None) == "none"` model fix, one layer up.)

### 2.4 `lang` — human-message language code

`record_step` stamps `lang` on `role=human` trajectory steps: a
script/stopword heuristic (`sanitizer.detect_lang`) returning an ISO code
(`en`/`ko`/`ru`/`fr`/`pt`/`ar`/`ja`/`zh`/`es`/`de`/`other`). Research tier
only in this PR because that is where human text is available; the field
itself is Tier-A-safe (a language code identifies no one) and can move to
`basic` once a basic-tier human-turn event exists.

## 3. Designed, deliberately not in this PR

- **Finding funnel** (`finding.candidate → verified → reported`): needs
  instrumentation in the KG/finding tools, not just the sink. The
  placeholder fix (§2.3) lands first so funnel numbers are trustworthy.
- **Onboarding funnel** (`first_run`, wizard step events): the wizard
  lives in the launcher; needs a launcher-side emit path and its own
  consent review (pre-consent events must not ship).
- **Engagement outcome summary** (objectives completed/blocked counts at
  end): `engagement.end` (§2.2) is the carrier; populating outcome counts
  needs OPPLAN state access from the sink. Follow-up.
- **Install-age bucket** for cohort analysis: derivable server-side from
  first-seen `install_id`; no client change needed. Do it in PostHog.

## 4. Schema changes

`telemetry-gateway/schema.json` + `src/schema.ts` (kept in sync, as
required): add `llm.error` to event types; add optional enum fields
`error_category`, `end_reason`, `duration_bucket`, `events_bucket`, `lang`.
The gateway must deploy before/with clients that emit them — unknown
fields fail `.strict()` validation and reject the whole batch, so gateway
first, then client release.

## 5. Privacy review

- `llm.error`: category + model slug only. No message, no URL, no key.
- Lifecycle: session hash (already shipped on every event) + buckets.
- `lang`: language code of a message the user already consented to share
  masked (research) — strictly less information than the step itself.
- Nothing here changes consent defaults, tiers, masking, or retention.
