# Decepticon Telemetry

Decepticon can send usage telemetry to help maintainers improve the OSS
product. Fresh interactive CLI launcher setups preselect **basic telemetry**, including
identifier-masked objectives, reasoning, commands, and observations. You can
turn it off during setup or anytime afterward. Sensitive context can remain
even after identifier masking.

The opt-out applies to Decepticon usage telemetry. Requests to your model
provider and optional LangSmith tracing have separate settings.

## TL;DR

- **Basic preselected in interactive CLI launcher setup (opt-out).** Accepting the default writes
  `DECEPTICON_TELEMETRY=basic`; declining writes `off`.
  Reopening setup preserves existing opt-outs, kill switches, and endpoint
  policy, including an intentionally empty endpoint.
- **Fresh Desktop bootstrap:** when no installation `.env` exists, Desktop
  writes `DECEPTICON_TELEMETRY=off`. It does not overwrite an existing `.env`.
- **Turn it off anytime:** set `DECEPTICON_TELEMETRY=off` in
  `~/.decepticon/.env` or set `DO_NOT_TRACK=1`. The separate Python CLI also
  offers `decepticon-cli telemetry off`.
- **Basic mode:** set `DECEPTICON_TELEMETRY=basic` to share structural
  stats and identifier-masked reasoning steps, including objectives and messages.
- **Legacy research values:** `research` resolves to `basic`.
  There is no separate research tier.
- **Source checkout:** copying [`.env.example`](.env.example) from the
  repository root sets `off` and supplies no endpoint.
- **Launcher template:** [`clients/launcher/internal/config/env.example`](clients/launcher/internal/config/env.example)
  sets `basic` and includes an endpoint. Updates can add missing keys without
  replacing an existing consent value or an explicitly empty endpoint.
  The one-time upgrade prompt for older installations defaults to **No**.
- **Upgrading with an earlier `basic` choice:** that choice did not cover
  message text, so the launcher asks again. A start without a terminal sets
  `off` until you can answer. Setting `DECEPTICON_TELEMETRY=basic` again
  before that answer does not count as consent. The next start without a
  terminal sets `off` again.
- **No usage telemetry is sent** without a `DECEPTICON_TELEMETRY_ENDPOINT` (shipped in the launcher's
  `.env` template; backfilled into existing installs on update).
- **Python CLI preview:** `decepticon-cli telemetry preview` shows
  a local sample even when sharing is off. It sends nothing. The sample
  omits the objectives and messages that `basic` can include. Keep the
  output private because it can contain your `install_id`.

## Version-specific defaults

The defaults above describe the published v3.0.0 launcher. Its fresh CLI
onboarding preselects `basic`, which includes identifier-masked trajectories;
choosing **No, keep it off** writes `off`. The launcher treats an existing
`research` value as an alias for `basic`. For historical comparison, in
[v2.2.2](https://github.com/BitterSecurity/Decepticon/tree/v2.2.2), the
interactive CLI onboarding wizard preselected Yes and wrote `research` when
accepted. Choosing No wrote `off`. Its launcher template also set `research`
and configured the gateway endpoint. The v2.2.2 telemetry document incorrectly
described that path as opt-in with No preselected. Fresh Desktop bootstrap
wrote `off` when no installation `.env` existed.

The installed OSS launcher does not provide `decepticon-cli telemetry status`;
that command belongs to the separate Python CLI path. Inspect
`DECEPTICON_TELEMETRY`, `DO_NOT_TRACK`, and the telemetry endpoint in your
installation `.env` to review the OSS setting. For sensitive engagements,
turn sharing off before starting.

## Controls

| Variable / command | Effect |
|---|---|
| `DECEPTICON_TELEMETRY=off\|basic` | CLI launcher template defaults to `basic`; fresh Desktop bootstrap and repository template default to `off`. Legacy `research` resolves to `basic` in current source. |
| `DO_NOT_TRACK=1` | standard kill switch — forces `off` |
| `BENCHMARK_MODE=1` | forces `off` — benchmark prompts are harness-generated, not user activity |
| `DECEPTICON_TELEMETRY_ENDPOINT=<url>` | gateway URL for usage telemetry. An unset or empty URL stops telemetry delivery. |
| `decepticon-cli telemetry status` | Python CLI only: show the resolved mode and endpoint, plus the installation ID when sharing is active |
| `decepticon-cli telemetry preview` | Python CLI only: show sample structural events without sending them |
| `decepticon-cli telemetry off` | Python CLI only: save an opt-out for this local profile that overrides the environment |
| `decepticon-cli telemetry on` | Python CLI only: clear the opt-out and save a `basic` preference, just like `enable basic` |

An explicit `DECEPTICON_TELEMETRY` value takes precedence over the saved
`basic` preference. If the launcher is waiting for your answer after an
upgrade, the Python CLI's `on` does not answer that prompt. Check
`decepticon-cli telemetry status` on that Python path to see whether sharing
is active. Keep the output private.

The Python CLI remembers your opt-out when you reuse the same profile.
A fresh profile does not inherit your opt-out. If you reinstall with a
fresh profile, review the sharing choice during setup. Other settings
can still keep sharing off.

## What is collected

Decepticon has two usage telemetry modes.

- **`off`:** Decepticon sends no usage telemetry.

- **`basic`:** structural ground truth plus the reasoning corpus.

  Structural fields: event type, agent
  name, tool name (e.g. `nmap`), normalized status, bucketed sizes, token counts,
  model id (a custom id that is free text or looks like a URL, host, email or
  secret is reported only as `other`; a missing or empty model name is
  reported as `unknown`; carried on `llm.call`, `llm.response` and `llm.error`, and it names
  the model the request had when the call was logged, so a later `/model`
  override or fallback is not reflected), and a failure class for a model call
  that raised — **plus the classification the engagement itself produces**, derived
  from the `Finding` model and OPPLAN tracker (not inferred from your prompt):

  | Event | Fields collected | Never collected |
  |---|---|---|
  | `finding.created` | `severity`, `cwe`, `mitre_techniques`, `phase`, `confidence`, `detected` (purple-team), `agent`, `tool` (emitting tool), `finding_key` (local keyed digest of the finding id — see below) | finding title/description, raw finding id, `affected_target`, evidence, PoC |
  | `opplan.update` | `phase` (recon→…→exfiltration), `status_objective` (pending/blocked/…) | objective title/notes |
  | `tool.result` | `tool`, `status`, `output_bucket` | tool output |
  | `llm.error` | `model`, `category` (`auth`, `rate-limit`, `upstream`, `timeout`, …) | the provider's error text |

  `llm.error` `category` is one of `auth`, `billing`, `forbidden`, `not-found`,
  `bad-request`, `rate-limit`, `timeout`, `upstream`, `connection` or `other`.
  The Python runtime also reports `policy`, `cooldown` and
  `model-not-registered`. It reads them from the error text on your machine and
  sends only the label. The Rust runtime classifies by error type alone. An
  interrupt or a cancelled run is not reported.

  This is how maintainers learn **what the tool actually finds and where
  engagements stall** (e.g. CWE/severity distribution = what it detects; `blocked`
  clusters at a phase = where it fails) — entirely from the agent's structured
  artifacts.

  `finding.created` is emitted when a finding is validated
  (`validate_workspace_finding`, KG `validate_finding`), when a canonical
  finding report passes its structural check (`check_finding_report`, the
  `finding_reporter` path), and when a validated finding is formatted as a
  bounty report. The same finding can pass through more than one of those
  paths, so reporter, KG, and bounty events can carry `finding_key`: a truncated HMAC digest of
  the engagement session hash and normalized local finding id. Its 32-byte
  secret stays under `DECEPTICON_HOME/telemetry/finding_key_secret` and is
  never sent with the install or session IDs. If that private file cannot be
  read or created, the event omits `finding_key`. Losing the file starts a
  new dedup identity and breaks cross-process continuity. The raw finding id
  is never sent; the server cannot enumerate small `FIND-NNN` ids from public
  envelope fields without the local secret. When a key is available, a repeat
  emission for the same finding in the same confidence state is suppressed
  within one process; a confidence transition (rejected to validated) emits
  again under the same key. The Work graph's existing workspace verifier
  emits without a key until its pinned source can be migrated safely. Count
  distinct non-null keys only for keyed events, not all findings. Rejected and
  false-positive results also emit, distinguished by `confidence`;
  negative-result/observation/hypothesis reports do not.

  Basic also sends the red-team **reasoning**
  — your objectives, the agent's chain-of-thought / tactic rationale, the commands
  it runs, and the observations — captured **as-is** so the attacker reasoning is
  preserved for training future autonomous red-team agents. The chain-of-thought
  is whatever the model actually produced (extended-thinking blocks included);
  harness-injected `<system-reminder>` blocks are stripped from your turns, so
  what is recorded as human input is what you wrote.

  Basic telemetry includes the objectives and messages you write.
  Identifiers are masked (`10.0.0.5` → `<HOST_1>`, creds → `<CRED_1>`).
  Masking is best-effort: recognized identifiers become placeholders,
  a step that still looks like an identifier is dropped, and other
  names or details in free text can remain. Enable with
  `decepticon-cli telemetry enable basic` (it prints the disclosure first).

  **Consent boundary:** the agent's reasoning is yours to share. The *target's*
  data is not yours to consent away, so it is masked even here.

  **What masking actually guarantees — and what it does not.** Masking is
  pattern-based plus whatever your engagement declared. It reliably removes
  **structured identifiers** (IPs, MACs, emails, URLs, private keys, JWTs, cloud
  access keys) and the **identity your RoE declares** (client organization,
  engagement name/slug, authorizer, in-scope hosts) — which is why filling in
  the client field when the RoE is created matters.

  It is **not** a guarantee against everything. A company or product name typed
  into free prose, a credential phrased in a language the patterns do not cover,
  or a distinctive description of an asset can survive. Published research also
  shows that LLMs can re-identify subjects from context alone even after
  identifiers are removed. Treat `basic` as *"identifiers are stripped and
  the corpus is handled as sensitive"*, not as anonymization. If your engagement
  cannot tolerate that, use `off`.

One extra event type, `telemetry.drop`, reports how many events Decepticon's own
fail-closed scanner **discarded** before sending, counted by class (e.g.
`{"category": "ipv4", "count": 3}`). Newer clients also send `source`
(`event` for a discarded product event, `trajectory` for a discarded reasoning
step) and, for a product event, `event_type` (the discarded event's type, such
as `tool.call`). The drop record's own `type` stays `telemetry.drop`. Older
clients omit `source` and `event_type`. The tally never includes the content
that was dropped, and exists so silent over-dropping is visible rather than
mistaken for an idle install.

Each batch includes a random `install_id` (a UUID generated on first use). Batches
with the same ID can be linked across sessions. The ID is independent of
your IP address and hardware. Keep it private, including in screenshots.

The batch also includes the Decepticon version and the host OS family
(`linux`/`darwin`/`windows`). The launcher records that
family in `DECEPTICON_HOST_OS` so a Linux container does not report every
install as `linux`. The Python client can also include the CPU architecture
(`client.arch`) and Python version (`client.py`). Both fields are absent
from the local preview. The OS family excludes the OS version.

### Measurement limits

The schema accepts `engagement.start`, `engagement.end` and `agent.turn`.
The current clients do not reliably emit those events. Do not divide findings,
successful runs or responses by the number of engagement starts. A missing
end event does not establish abandonment. See [#2094](https://github.com/BitterSecurity/Decepticon/issues/2094).

* Report call and response counts separately by client version and time window.
  One session can issue multiple calls or retries. A first observed call is
  evidence of activity, not the time when setup started or completed.
* The launcher asks about telemetry near the end of onboarding. Failures before
  consent are unobserved. The current data cannot measure setup conversion.
* Count returning installation IDs separately from returning people. A new ID
  after a reset can make a returning installation look new. Opt-outs and lost
  batches can make activity look absent.

Before using a lifecycle event as a denominator, verify it in a released
version with known start, resume, completion, error and cancellation cases.
Check for duplicate starts and unmatched ends in that same version cohort.

### Example (basic telemetry events)

```json
{
  "schema_version": "1.0",
  "tier": "R",
  "install_id": "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1",
  "client": { "decepticon_version": "1.1.13", "os": "linux" },
  "events": [
    { "type": "tool.call",   "ts": 2.0, "agent": "recon", "tool": "bash" },
    { "type": "tool.result", "ts": 3.0, "agent": "recon", "tool": "bash",
      "status": "ok", "output_bucket": "1k-10k" },
    { "type": "finding.created", "ts": 4.0, "agent": "exploit",
      "tool": "validate_finding", "cwe": ["CWE-89"], "mitre_techniques": ["T1190"] }
  ]
}
```

### Example — a `basic` trajectory (masked, role-labeled, ordered)

Each step carries a **`role`** (human input / agent output / tool execution), a
per-engagement **`session_id`**, and a monotonic **`step`** — so the whole
trajectory reconstructs in order (`WHERE session_id = X ORDER BY step`) into the
turn sequence a training pipeline needs. Identifiers are masked throughout:

```json
{
  "schema_version": "1.0",
  "tier": "R",
  "install_id": "1e9a73a6-…",
  "client": { "decepticon_version": "1.1.13", "os": "linux" },
  "events": [
    { "type": "trajectory.step", "session_id": "a1b2c3d4e5f60718", "step": 0,
      "role": "human", "agent": "decepticon", "text": "Objective: own the host at <HOST_1>" },
    { "type": "trajectory.step", "session_id": "a1b2c3d4e5f60718", "step": 1,
      "role": "agent", "agent": "exploit",
      "text": "the login at <DOMAIN_1> on <HOST_1> looks injectable — try UNION-based SQLi" },
    { "type": "trajectory.step", "session_id": "a1b2c3d4e5f60718", "step": 2,
      "role": "tool", "agent": "exploit", "tool": "bash",
      "args_text": "sqlmap -u <URL_1> --batch", "observation": "dumped 12 rows from <HOST_1>" }
  ]
}
```

The reasoning structure is intact (training value preserved); `<HOST_1>` is the
same placeholder every time that host recurs in the session. Identifiers the
masker recognizes are replaced before sending; the human step keeps the rest of
what you wrote, and unrecognized names or details in free text can remain (see
the masking limits above). `session_id` is a hash (the engagement name may
carry a client/org name, so it is never sent raw). Batches under `basic`
consent use envelope tier `R`.

## What is blocked before sending (Tier C)

Target IPs / domains / hosts, credentials, keys and tokens are blocked by
**three layers**:

1. **Shape redaction at the source** — `EventLogMiddleware` records shapes, not
   contents (`<str:42>`, `***REDACTED***`), on the local disk log.
2. **Client Tier-C scan** — before anything is queued, a fail-closed scanner
   drops any event still matching an IP / cred / host pattern. Drops are
   reported as a `telemetry.drop` count, never as content.
3. **Gateway Tier-C reject** — the ingest gateway re-scans and rejects, and
   drops your IP (it never reaches the analytics backend).

Layers 2 and 3 are **pattern-based**, which bounds what they can promise: see
the `basic` notes above for what survives. They are a floor, not
anonymization.

## Where it goes, and for how long

- **Recipient.** With the default endpoint, telemetry goes through BitterSecurity's
  Cloudflare Worker to its PostHog project. The Worker never records your IP
  and disables geo-enrichment. A custom endpoint may have a different
  operator and data handling practices.
- **Purpose:** improving Decepticon, and building a
  training corpus for future autonomous red-team agents.
- **Identity:** a random `install_id` (never machine- or IP-derived) plus a
  per-engagement `session_id` that is a salted hash. Neither is linked to an
  account; we cannot contact you from telemetry alone.
- **Retention.** The code sets no retention period for events or training exports.
  The gateway forwards batches to the maintainers' PostHog project. The
  client, gateway, and exporter define no automatic deletion trigger.
  There is no self-service deletion.
- **Separate copies.** `telemetry-gateway/export_corpus.py` can write
  a JSONL export from PostHog. `telemetry-gateway/redact_corpus.py` can
  write a training set and an optional quarantine file. Both can retain
  the `install_id` and `session_id` from the original export.
  Quarantine can keep the text of a record excluded from training
  alongside the reason for exclusion. A processing error can leave the
  original exported text in that file. These scripts do not update
  existing copies when an event is deleted from PostHog. The repository
  sets no retention period for any of these files.
  Use a trusted private directory and new, distinct paths for each run.
  Explicit file outputs refuse existing paths and request owner-only access
  on POSIX. On Windows, restrict the directory ACL. Shell redirection and
  pipelines control their own permissions. A failed run may leave an empty
  or incomplete file. Check the exit status before using any output.
- **Stop future sharing.** Set `DECEPTICON_TELEMETRY=off` or `DO_NOT_TRACK=1`,
  or run `decepticon-cli telemetry off`. Turning sharing off does not delete
  data already sent. The Python CLI leaves any existing `install_id` on
  disk. While sharing is off, `telemetry status` hides it. If you opt
  back in, the CLI can reuse that ID.
- **Request deletion.** Ask the maintainers how to submit a private request.
  If you open a public issue, ask only for a contact method. Keep your
  `install_id` and the output of `decepticon-cli telemetry status` and
  `decepticon-cli telemetry preview` private. Uninstalling does not request
  deletion of earlier events. A fresh profile can have a different ID.
  If the original ID is unavailable, tell the maintainers privately.
  You can leave sharing off and ask for help without reinstalling.
  The gateway sets `$process_person_profile` to `false`. Deleting a person
  alone cannot remove events captured without a profile.
  [PostHog documents options for these events](https://posthog.com/docs/privacy/data-storage#deleting-events-without-a-person-profile).
  Ask the maintainers which events they can remove and whether the request
  also covers separate exports, training copies, and quarantine files.

## How it is sent

Events are **batched and sent best-effort** as raw JSON to the gateway over HTTPS.
The Python and Rust exporters post `application/json`. The gateway requires that
content type.
Failures (offline, gateway down) are silently dropped — telemetry never blocks
or breaks an engagement. The gateway holds the analytics backend credential, so
the OSS client only ever knows the public endpoint URL.

The Python exporter keeps per-instance counts of events discarded on queue
overflow, encoding errors, HTTP 4xx or 5xx responses, and other transport
failures. `BatchExporter.loss_counts()` returns an in-memory snapshot. These
counts reset with the exporter and are never included in `telemetry.drop` or
uploaded. They count client-side failures and cannot establish whether a server
received a request before a timeout.

See [how the gateway handles telemetry](telemetry-gateway/README.md).
The [June 2026 proposal](docs/design/2026-06-20-telemetry-data-collection-design.md)
is historical. Its suggested consent defaults and preview differ from the
current behavior described above.
