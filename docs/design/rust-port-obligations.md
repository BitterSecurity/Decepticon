# Rust port obligations

Behavior that exists in the Python runtime (or a shared component) and that the
Rust Quantum runtime must match before it can become the only execution path.
An obligation is closed only by a merged PR whose verification exercises the
Rust path. Python-only feature PRs that merge add an entry here.

Each entry states the Python source of truth, the current Rust state at the
commit the entry was last checked, and the evidence that closes it.
Component callers and current versus target owners are listed in the
[A1 system map](../architecture/system-map.md). The LangGraph-compatible
surface those callers use is recorded in the
[A2 runtime contract](../architecture/runtime-contract.md). This file remains
the obligation list; the map and the contract do not close an obligation.

## Open

### Telemetry

- Source: maintainer decision 2026-12-25 (#1797, #1805). Python emits
  structural events and, with basic consent, masked trajectory steps, with
  fail-closed Tier-C scanning. Off ships nothing. A stored `research` value
  maps to basic.
- Rust: the event-log path ships structural events and, with basic consent,
  masked trajectory steps. `research` maps to basic. Off ships nothing.
  Finding and OPPLAN ground-truth emitters now match the Python
  `record_finding` and `record_phase` payloads on
  `validate_workspace_finding` and `update_objective`. The unattached
  Quantum `validate_finding` tool now emits the same finding payload
  after a graph persist. Unattached Quantum tools `bounty_scope_check`
  and `format_bounty_report` now exist in `research/bounty.rs` and match
  the Python bounty JSON, graph, markdown, and `record_finding` payload.
  They are not registered on live role inventories. This does not close
  Telemetry: remaining emitters and gateway-schema verification are
  still open.
- Closed by: Rust emits the same event schema under the same consent states and
  Tier-C scanning, verified against the gateway schema.

## Closed

### Claude OAuth refusal as `content_filter`

- Source: #1456, #1822. The shared LiteLLM handler now reports refusals as
  `finish_reason: content_filter` with `stop_details`. Maintainer decision:
  ordinary invoke and stream match Python.
- Closed by: `runtime/quantum-agent/tests/content_filter_refusal.rs`
  `ordinary_invoke_and_stream_keep_content_filter_refusal` starts the real
  `server` binary against a loopback OpenAI mock of a Claude OAuth-style
  refusal. The mock returns empty assistant content and
  `finish_reason: content_filter`. A streamed refusal uses a LiteLLM-shaped
  final chunk with `delta: {}`. `POST /runs/wait` with
  `assistant_id: decepticon` returns HTTP 200, an empty AI turn, and
  `finish_reason: content_filter`; the mock sees `stream: false`.
  `POST /runs/stream` with `stream_mode: ["values", "messages"]` returns
  HTTP 200, a last `values` AI message that is empty with
  `finish_reason: content_filter`, and no error event; the mock sees
  `stream: true`. Neither path raises `ContentFilterFinishReasonError`.
  Structured parse and HTTP 400 `content_filter` stay out of scope.

### Windows event log append

- Source: #1747. Python only runs inside Linux containers; the Rust runtime
  runs natively on Windows for the desktop app, so it must provide the event
  log there itself.
- Closed by: `event_log.rs` `open_event_file` on Windows opens with
  `FILE_FLAG_OPEN_REPARSE_POINT`, then rejects a non-file, a link count other
  than 1, and `FILE_ATTRIBUTE_REPARSE_POINT`. `append_line` takes `file.lock()`
  around the write. On native Windows `6c6d52a0`, an independent recheck ran
  `cargo +1.100 test --locked --lib event_log` and printed `27 passed`. That
  filter also ran telemetry tests under `event_log` and
  `proxy_key::tests::refusal_and_event_log_omit_both_keys`. Named reruns passed
  `symlink_cannot_redirect_event_writes`,
  `hard_link_cannot_redirect_event_writes`, and
  `concurrent_writers_leave_complete_json_lines`. The same host printed
  `6 passed` for `cargo +1.100 test --locked --lib summarization`.

### Operator-configurable LLM timeout

- Source: #1621, #1823. Python honors `DECEPTICON_LLM_TIMEOUT_SECONDS` (whole
  request guard) and `DECEPTICON_LLM__TIMEOUT` (transport), and reports only
  guard expiry as `LLMTimeoutError`.
- Closed by: #1846 reads the same two variables in `llm_timeout.rs`. Unset
  values keep a 600 s request deadline and a 120 s transport timeout. Quantum
  owns the whole-request guard. `apply_llm_timeouts` leaves crate
  `config.timeout` unset and keeps transport on `read_timeout`. Guard expiry
  raises `LLMTimeoutError` with `LLM request timed out after N seconds`. A
  transport timeout stays `OpenAITimeoutError`. `provider_failure` treats
  `LLMTimeoutError` as a fallback trigger. Loopback hold-open checks:
  request 0.2 s with transport 5 s printed
  `LLMTimeoutError: LLM request timed out after 0.2 seconds`; request 5 s
  with transport 0.2 s printed `OpenAITimeoutError: Request timed out.`.
  `scripts/dev-rust.sh --focused +1.100 test --locked --offline --lib -- llm_timeout run_controls model_override --nocapture`
  passed 28 tests, including the `LLMTimeoutError` fallback graph test.

### Quantum specialist task-return handling

- Source: Python `middleware/search_runtime.py` `_returned` and
  `middleware/search_evidence.py` `import_specialist_edits`. After every
  coordinator `task` return, write `search_task_events`, import assigned
  verifier or reporter finding edits, rematerialize, restore canonical files
  on a failed or rejected return, record unresolved `search_recovery_events`,
  refuse the next `task` for `review_required` or `restoration_pending`, and
  clear unresolved recovery events after a successful `publish_artifacts`.
- Closed by: PR 1880 merged as `86887c45`. Rust `search::specialist_return`
  owns that return Command. `SearchCheckpointMiddleware` holds the coordinator
  `BackendRef`. Focused scripted-model graph tests dispatch specialists with
  `task_id` and `plan_revision` on an `EngagementBackend` workspace and cover
  reporter import, verifier attestation import, `review_required`, rejected
  import restore, status-error restore, failed non-writer restore,
  `restoration_pending`, recovery clear-out after `publish_artifacts`, child
  `artifact_registry` drop, and state-backed Command `files`. On `86887c45`,
  `scripts/dev-rust.sh --focused +1.100 test --locked --offline --lib -- search::specialist_return --nocapture`
  passed 8 tests. Receipt writing remains later work.


### Quantum search-document publication

- Source: Python `artifacts/storage.py` `materialize` and
  `middleware/artifact_tools.py`. Create, edit, and commit publish after the
  checkpoint mutation. `publish_artifacts` retries the current registry.
- Closed by: Rust `artifact::materialize` writes `/workspace/` snapshots, views,
  alias redirects, the information log, and `plan/artifact-registry.json` as
  indent-2 JSON with no trailing newline. Only download `file_not_found` means
  missing. State-backed writes return on the Command `files` channel. Focused
  tests read the published files back from an `EngagementBackend` workspace,
  including retry, alias, info-log, and failed upload cases. Receipt writing
  remains later work.

### Skill frontmatter block scalars

- Source: review of #1773. Python `skill_audit.frontmatter.parse_frontmatter`
  reads YAML block scalars (`description: >` plus indented lines).
- Closed by: `skills.rs` reads `name` and `description` through the Rust
  `skill_audit` parser. `load_skill` headers and the shipped `SKILL.md` corpus
  match that parser, including folded descriptions that previously rendered as
  `>`.

### Plugin resolution status on `/_decepticon/bundles`

- Source: #1771. Python `server/plugins_api.py` returns `resolution`
  (`source`, `value`, `enabled`) from `explain_enabled_bundles()`.
- Closed by: Rust `/_decepticon/bundles` includes the same `resolution`
  fields. The shared fixture
  `runtime/quantum-agent/tests/fixtures/plugin_allowlist_parity.json` records
  the Python `source`, `value`, and `enabled` for every case, and both the
  Python loader test and the Rust `explain_runtime_bundles_at` test match
  those fields.

### Tool-call id synthesis for streamed calls without an id

- Source: #1325 (issue #1321). Python assigns an id when a provider streams a
  tool call whose assembled id is `None`.
- Closed by: the Rust `patch-tool-calls` slot synthesizes a `call_` id for
  missing or empty tool-call ids on the model response and on resumed history.
  Graph replay pairs the matching `ToolMessage.tool_call_id` with that same
  synthesized id. A completed pair stored with an empty result id is rebound
  on resume. Existing ids stay unchanged, and dangling valid-id calls are
  still patched.

### `finalize_search` terminal-status contract and diagnostics

- Source: #1508 (issues #1382, #1655). Python `middleware/search_tools.py`
  rejects `search_exhausted` unless every hypothesis/attack-plan artifact has
  `metadata.status` in `{refuted, blocked, independently_verified}`, and the
  error names each offending candidate and the accepted values.
- Closed by: Rust `finalize_search` rejects the same unresolved candidate
  sets with the same actionable message. Focused tests cover missing,
  uncommitted, invalid, truncated, and over-limit blockers, and accept
  committed `refuted` and `blocked` statuses. Unattested
  `independently_verified` still fails closed until a verifier attestation
  path exists. Receipt writing and the other dispositions remain later work.
