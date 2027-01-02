# Decepticon project audit and improvement backlog

Audit date: 2026-12-26. Source snapshot: `11564c75893f44ca8f9c389036d8c11c1ba55e26`, fetched and confirmed against remote `main`. Branch: `audit/project-20261226`.

This is a dated, pre-v3.0.0 audit. Its "latest release" statements describe
the audit date, not the current published release. For current installation
and commands, use the [v3.0.0 release notes](https://github.com/BitterSecurity/Decepticon/releases/tag/v3.0.0)
and [getting started](getting-started.md).

## Remediation qualification

The remediation branch `fix/audit-integration-20261227` integrates the audit
changes onto main snapshot `6c6d52a099f25518cd550b35d0f7e2d13d444234`.
[PR #1896](https://github.com/BitterSecurity/Decepticon/pull/1896) retains the
earlier implementation and review history; its generated graph identities
conflicted with subsequent main changes. The replacement fingerprints the
combined source tree, including local SDK build inputs, and preserves main's
historical graph-pin fixture unchanged.

**Telemetry policy:** OFF/BASIC remains the supported contract. Launcher setup
and the environment template default to BASIC; BASIC includes identifier-masked
objectives, messages, reasoning, commands and observations. Legacy `research`
values resolve to BASIC. Standalone unset configuration, explicit opt-outs,
kill switches and an empty endpoint retain their existing behavior. Masking
does not guarantee removal of identifying free text; this is not a
structural-only default or a claim of anonymization.

The [authorized scope](#scope-and-evidence) remains defensive maintenance.
The following evidence uses synthetic data and local fixtures, without model,
provider or target calls. All later sections preserve the **original audit
snapshot**; their source locations, backlog counts and read-only verification
limits are historical, not current replacement-branch results.

| Evidence | Finding/path coverage | Local result |
| --- | --- | --- |
| E09 | F01/F06/F12/F15; permission admission, planning storage, privacy parsing and timestamp handling | Exact installed distributions: 17 edited Python test files plus the telemetry unit directory; 676 passed, 72 subtests passed, 13 POSIX-only cases skipped on Windows. WSL is not installed. |
| E10 | F07/F08/F09/F10; delegated observation → durable owner → transcript/history readback | 64 focused Runtime tests, including a fresh PostgreSQL 18.7 loopback projection; 29 sandbox transport/session tests; 2 real native desktop host tests against the compiled Work server. All 95 passed. |
| E11 | F05/F10/F11; keyboard cancellation and session identity through actual consumers | CLI consumer regressions: 134 passed. Shared streaming, CLI and desktop typechecks and desktop production build passed. Actual browser renderer fixture passed with no page errors; this is not a new packaged-desktop qualification. |
| E12 | F12/F13; corpus-verdict validation and incremental ingress byte budget | Gateway typecheck and 46 worker tests passed; offline corpus self-test confirmed malformed synthetic model replies fail closed. No model calls were made. |
| E13 | F04 and consent/profile preservation | Scoped launcher command, updater, configuration and migration tests passed. Direct compiled-test ConPTY interaction verified default BASIC and explicit OFF each persist and reload from a temporary environment file. |
| E14 | F02/F03/F14; release rendering and required CI dependency handling | Real Bash aggregate and render-only Compose regressions passed within E09; actionlint passed for all six changed workflows. No services were started by Compose and no release was dispatched. |
| E15 | Warning and source-contract checks | Ruff check/format passed for 39 Python files. Project basedpyright: 971 files, zero errors, 1,032 nonfatal warnings remaining. The two cleaned filesystem/tool-call test modules have zero errors and warnings. Runtime and sandbox formatting and library Clippy with `-D warnings` passed; final Runtime compilation emitted no warnings. |

The Windows reference-staging warning is fixed by keeping Unix-only symlink
reads inside the Unix compilation branch, without suppressing diagnostics.
Native desktop formatting and test compilation also passed. Qualification used
the repository Rust development wrapper and its coordinated shared target.

Remaining limits are explicit: the 13 POSIX cases still need a POSIX host;
project-wide type-warning debt is not closed; the two high CodeQL path findings
on the earlier audit PR still require maintainer disposition of the privileged
daemon's filesystem trust boundary. They were not dismissed or suppressed.
Dependency-fixture remediation remains separately tracked in
[PR #1900](https://github.com/BitterSecurity/Decepticon/pull/1900).
No default-runtime switch, release, hosted-CI success or complete security
certification follows from these local results.

## Executive assessment

The immediate priorities are authorization parsing, reliable operator cancellation, release-path correctness, and durable-state failure containment—not additional product surface. This review identifies 15 source-backed engineering findings across the default Python/CLI path, release tooling, telemetry, and Rust/desktop previews. Two independent defects block the reviewed release pipeline: candidate rendering lacks required variables, and final publication references an unresolved Action revision. Windows self-update also selects an asset name inconsistent with the actual published assets and can announce success after failure. Rust remains an opt-in preview; its lifecycle defects must not be described as regressions in the installed Python backend. The project has useful safety contracts and meaningful existing checks, but release/preview distinctions, backlog state, and enforced qualification need tighter alignment.

This is a broad, risk-based source audit, **not an exhaustive line-by-line certification or a penetration test**. Source-derived runtime consequences below are marked **[INFERENCE]**; application reproduction was not performed.

## Scope and evidence

### Scope summary

- **Authorization:** the project owner's request to audit the repository and its TODOs.
- **In scope:** first-party Python/core/SDK boundaries, Rust runtime and durable state, launcher/CLI/shared streaming/desktop, Compose and containers, install/update/release/CI, telemetry handling, architecture contracts, TODO markers, and live issue/PR/release metadata.
- **Network profile:** read-only Git fetch and GitHub metadata requests. No application endpoints, targets, provider calls, credential stores, or operator installations were accessed.
- **Excluded:** offensive capability development, exploitation, cryptanalysis, real engagement data, exhaustive third-party/upstream runtime implementation review, and SaaS/private infrastructure.
- **Mutation:** this report only; no production source, workflow, dependency, issue, protection, release, or changelog changes.

The inventory contained 3,348 tracked paths. Directory coverage does not mean every path was read. Review concentrated on entry points, trust boundaries, consumers, persistence transitions, failure handling, and the corresponding existing test sources.

### Evidence register

All source evidence is pinned to the full snapshot SHA above; source hashes are n/a because the Git object identity is the reproducible reference. GitHub metadata reflects the audit-time snapshot and may subsequently change.

| ID | Source reference and observed evidence | Reproduction / limitation |
| --- | --- | --- |
| E01 | Local source at the pinned SHA; architecture, manifests, call paths and existing test sources | `git show 11564c75893f44ca8f9c389036d8c11c1ba55e26:<path>` for each cited path. Static review, not executed behavior. |
| E02 | [Latest final release](https://github.com/BitterSecurity/Decepticon/releases/tag/v2.2.2): `v2.2.2`, published 2026-10-28; Windows assets end in `.exe` | `gh release view v2.2.2 --repo BitterSecurity/Decepticon --json tagName,publishedAt,assets` |
| E03 | Invalid publication Action revision returned HTTP 404; the revision used elsewhere resolved | `gh api repos/docker/login-action/git/commits/c94ce9fb468520275223c573574b00df6fe4bcc9`; compare with `c94ce9fb468520275223c153574b00df6fe4bcc9`. |
| E04 | Exact source SHA: 22 reported check runs; required aggregate and security scans succeeded, while runtime/client/build lanes were skipped | `gh api repos/BitterSecurity/Decepticon/commits/11564c75893f44ca8f9c389036d8c11c1ba55e26/check-runs` |
| E05 | [PR #1883](https://github.com/BitterSecurity/Decepticon/pull/1883), head `03a5938f6f70b898989d19aa539a1c0013eb4b15`: renderer regression and Windows package checks both succeeded | `gh pr view 1883 --repo BitterSecurity/Decepticon --json headRefOid,statusCheckRollup` |
| E06 | Active main ruleset requires only `CI OK (required status)`; zero approving reviews required; strict up-to-date checking is disabled | `gh api repos/BitterSecurity/Decepticon/rulesets/14869722` |
| E07 | Open issue and PR inventory; closed parity gate with unchecked acceptance criteria | `gh issue list --repo BitterSecurity/Decepticon --state open --limit 1000 --json number,title,labels`; `gh pr list --repo BitterSecurity/Decepticon --state open --limit 100 --json number,isDraft`; `gh issue view 1254 --repo BitterSecurity/Decepticon --json state,closedAt,body` |
| E08 | Source TODO inventory: four actionable uppercase markers, distinguished from task-list terminology, fixtures and corpus text | Search `TODO`, `FIXME`, `HACK` and `XXX` in runtime, clients, packages, scripts, config and telemetry; manually classify the matches. |

### Verification actually performed

- Fetched `origin/main` and confirmed the reviewed SHA in a separate checkout.
- Traced reported defects to their producers, consumers, guards, and available regression-test sources.
- Read live GitHub release assets, exact-head checks, PR qualification, ruleset, backlog, and Action revision metadata.
- **No local application tests, builds, benchmarks, installations, service startup, or fresh SCA scans were run.** This was a read-only investigation, not a change verification or release qualification. Local Semgrep, Trivy and OSV-Scanner executables were unavailable; hosted scan outcomes are identified separately rather than represented as local work.
- Existing test names and suggested checks below are future acceptance criteria, not claims of passing tests.

## Findings

Priority is engineering urgency, not CVSS: **P1** means correct before the next affected release or before promoting the affected preview; **P2** means the next bounded reliability/security hardening batch. Every finding is **validated by source review, runtime-unverified**, with high confidence in the cited code behavior. E01 applies to every finding; additional evidence is listed where relevant.

### F01 — P1: malformed permission flags become enabled permissions

**Location:** `packages/decepticon-core/decepticon_core/types/roe.py:128`; `packages/decepticon/decepticon/middleware/policy_compiler.py:128`. **Evidence:** E01.

`MachineEnforcement.from_dict()` applies Python `bool()` to permission fields instead of requiring JSON booleans. The compiler removes sensitive-domain restrictions when the resulting flag is truthy. Operator validation in `packages/decepticon/decepticon/authorization.py:16` validates the separate `RoE` schema, not a strict machine-enforcement schema.

**Impact [INFERENCE]:** malformed operator configuration can broaden authority contrary to its apparent false value. It does not independently add an in-scope target, and upstream metadata protections remain separate.

**Action:** reject non-boolean permission values before admission. **Acceptance:** real booleans and malformed scalar/collection types through both provisioning and policy compilation; rejected input must not produce an admitted policy.

### F02 — P1: downloaded-candidate qualification cannot render base Compose

**Location:** `scripts/maintenance/qualify-candidate.sh:35`; `docker-compose.yml:42`; `.github/workflows/release.yml:508`. **Evidence:** E01.

Qualification creates an empty `.env` and renders under `env -i` without the installation variables required by Compose's `${VAR:?...}` expressions. Both staging and publication invoke it.

**Impact [INFERENCE]:** rendering stops before candidate identity and proxy qualification. Correct placeholder handling already exists in the ordinary CI Compose validator and installers.

**Action:** supply isolated render-only fixtures for every required variable. **Acceptance:** render downloaded candidate configuration with empty temporary onboarding state, without starting services or writing operator secrets.

### F03 — P1: final publication references an unresolved Action revision

**Location:** `.github/workflows/release.yml:564`. **Evidence:** E01, E03.

The publication job references `docker/login-action@c94ce9fb468520275223c573574b00df6fe4bcc9`. Its Git object does not resolve. Other jobs reference the resolving `c94ce9fb468520275223c153574b00df6fe4bcc9`.

**Impact [INFERENCE]:** final publication cannot initialize the Action. After F02 is corrected, this separate defect can interrupt the flow after the preceding PyPI publication job. No partial publication was observed during this audit.

**Action:** use the reviewed valid immutable revision consistently. **Acceptance:** resolve every release-workflow Action revision against its upstream; syntax lint alone does not prove a revision exists.

### F04 — P1: Windows self-update selects the wrong asset and errors can still report completion

**Location:** `clients/launcher/internal/updater/updater.go:555`; `clients/launcher/cmd/update.go:87`; `scripts/install.ps1:249`. **Evidence:** E01, E02.

Self-update requests `decepticon-windows-<arch>`, while the installer and published release use `decepticon-windows-<arch>.exe`. The command warns on `ApplyUpdate` failure, then prints `Update complete` and returns success. Forced configuration/image refresh also converts failures into warnings followed by success.

**Impact [INFERENCE]:** Windows binary upgrades fail and users/scripts receive a false completion result, potentially after configuration/images have changed. The missing match prevents replacement with an incorrect binary; POSIX naming matches.

**Action:** centralize platform asset naming and propagate update failure/partial-application state. **Acceptance:** independent published-style `.exe` asset fixtures and command exit/output assertions for binary, config and image failures.

### F05 — P1: emergency cancellation is discarded while pause is pending

**Location:** `clients/cli/src/hooks/useAgent.ts:909`; `clients/cli/src/hooks/useAgent.ts:929`; `clients/cli/src/hooks/useGlobalKeybindings.ts:107`. **Evidence:** E01.

The first Ctrl+C sets `switchingRef` while awaiting pause acknowledgment. The documented second Ctrl+C calls hard cancel, whose first guard returns when that same flag is set.

**Impact [INFERENCE]:** the hard-cancel request is silently lost when pause is slow or fails. Cancellation after pause completes still works; mode-switch serialization is otherwise intentional.

**Action:** distinguish pause-in-progress from client switching and retain cancellation escalation. **Acceptance:** exercise the actual keyboard-to-hook path with delayed metadata and pause acknowledgment; the same run must receive cancellation and a late pause must not overwrite its final state.

### F06 — P1: default planning completion validates a different filesystem authority

**Location:** `packages/decepticon/decepticon/agents/standard/soundwave.py:162`; `packages/decepticon/decepticon/tools/interaction/complete_planning.py:70`; `packages/decepticon/decepticon/tools/interaction/complete_planning.py:200`; `packages/decepticon/decepticon/backends/openshell_local.py:445`. **Evidence:** E01.

Default planning writes through the sandbox backend, but default completion reads host-local `Path(workspace)/plan`. The local OpenShell resolver captures/transfers approved RoE into the separately managed sandbox; matching path strings do not establish shared storage for the other planning documents.

**Impact [INFERENCE]:** valid current sandbox drafts appear missing, or stale host documents are validated instead. The trusted `planning_document_source=` adapter handles remote storage, but the default composition does not supply it. Genuinely shared legacy mounts are counterevidence, not the default OpenShell contract. A draft-ready event is not execution approval.

**Action:** validate from the same run-scoped storage authority that owns the drafts, retaining read-only operator RoE custody. **Acceptance:** separate synthetic host/sandbox stores, including conflicting stale host documents; completion must validate only the current authoritative bundle.

### F07 — P1, preview: delegated observation encoding can terminate the Work service

**Location:** `runtime/quantum-agent/src/quantum_invocation.rs:2033`; `runtime/quantum-agent/src/quantum_invocation.rs:1103`; `runtime/quantum-agent/src/work_store/quantum_run.rs:1032`. **Evidence:** E01.

Delegated text is bounded by raw UTF-8 bytes, while durable storage bounds the complete encoded JSON envelope. Escaping can exceed that envelope limit; observation preparation then fails, and the commit path panics. The supervisor treats owner failure as a reason to shut down the service. Delegated stream emission precedes its separate checkpoint-copy truncation.

**Impact [INFERENCE]:** ordinary delegated content with sufficient encoding expansion can interrupt unrelated Work operations. Root assistant-text projection already sizes the encoded envelope correctly and has focused test sources; that protection does not cover delegated projection.

**Action:** apply encoded-envelope-aware limits and handle rejected observations without panicking the service owner. **Acceptance:** delegated messages/tool results through the real commit boundary with escaped and multibyte content; retain a bounded truncation indicator and keep another Work available.

### F08 — P1, preview: invalid lifecycle requests are treated as fatal storage-authority loss

**Location:** `runtime/quantum-agent/src/work_quantum.rs:299`; `runtime/quantum-agent/src/quantum_invocation.rs:738`; `runtime/quantum-agent/src/quantum_invocation.rs:517`. **Evidence:** E01.

The preview Work API accepts invocation operations without a lifecycle compatibility prefilter. Durable saver/claim operations reject incompatible state transitions, but their errors are collapsed into fatal `DurableState`; the supervisor makes the invoker unavailable and requests process shutdown.

**Impact [INFERENCE]:** a stale or inappropriate authorized control request can stop the shared Work service. Request-ID replay and active-run protections exist but do not cover fresh IDs in incompatible states. This is reachable through the authenticated preview API/local attach surface, **not an established current desktop-button path**.

**Action:** separate ordinary lifecycle/revision rejections from indeterminate durable-authority failures. **Acceptance:** invalid operation/state combinations leave state unchanged, dispatch nothing, request no shutdown, and do not interrupt another run.

### F09 — P2, preview: transcript pagination rejects large whole checkpoints

**Location:** `runtime/quantum-agent/src/dc_v1.rs:225`; `runtime/quantum-agent/src/dc_v1.rs:664`; `runtime/quantum-agent/src/dc_v1.rs:709`. **Evidence:** E01.

The endpoint fetches and applies a 1 MiB ceiling to the complete thread state before applying the requested transcript window.

**Impact [INFERENCE]:** even a one-event page fails once the checkpoint exceeds that limit; unrelated state-backed files can cause it. Scope validation remains present and persisted data is not deleted.

**Action:** obtain transcript windows from an authoritative bounded/paginated source. **Acceptance:** cursor continuation from checkpoints over 1 MiB, including large non-message state, without relaxing scope rejection.

### F10 — P2, preview: missing execution observations hide saved desktop conversation history

**Location:** `clients/desktop/src-tauri/src/work.rs:632`; `runtime/quantum-agent/src/work_service.rs:1158`; `clients/desktop/src/app.tsx:190`. **Evidence:** E01.

An execution intent can exist before its first run. Readback returns not-found; native code handles missing intent as empty but propagates missing run. The renderer loads history and execution with one `Promise.all`.

**Impact [INFERENCE]:** an absent execution record prevents successfully fetched conversation history from being displayed. No-intent and existing-run cases already have working code paths; this is not a claim that the missing execution UI has shipped.

**Action:** model absent execution data separately from absent Work and decouple history rendering from observation failure. **Acceptance:** reopen saved intake with an intent and no run; history remains visible and absence is represented normally.

### F11 — P2: CLI normalization drops delegated invocation identity

**Location:** `clients/cli/src/hooks/useAgent.ts:448`; `clients/shared/streaming/src/sessions.ts:46`; `runtime/quantum-agent/src/subagent_transcript.rs:60`. **Evidence:** E01.

The runtime emits `session_id`, and the shared grouper supports invocation-level `sessionId`; the CLI adapter does not preserve it across delegated events.

**Impact [INFERENCE]:** overlapping invocations of the same role are grouped together, terminal events can close the wrong display session, and another display session remains running. Different roles and sequential invocations are counterexamples.

**Action:** preserve invocation identity consistently across event types. **Acceptance:** interleaved same-role events through the actual normalizer and grouper, checking independent results and terminal state. This is observation correctness, not a recommendation to expand autonomous dispatch.

### F12 — P2: malformed privacy-verifier replies are accepted as clean

**Location:** `telemetry-gateway/redact_corpus.py:287`; `telemetry-gateway/redact_corpus.py:295`. **Evidence:** E01.

Model replies are parsed as JSON but not validated against the expected field/type schemas. Missing verifier fields fall through to `clean`; malformed identifier collections can also be ignored. Exceptions are quarantined, but structurally invalid JSON objects need not raise.

**Impact [INFERENCE]:** exported research records can receive a clean privacy verdict without a valid verification decision. This does not establish that any actual identifying record was exported.

**Action:** validate both response schemas and quarantine nonconforming results. **Acceptance:** missing fields, wrong types, and empty invalid verdict objects must never produce a clean output decision. Keep training/export use paused for records without a valid privacy decision.

### F13 — P2: telemetry ingress does not enforce its body limit while reading

**Location:** `telemetry-gateway/src/index.ts:63`. **Evidence:** E01.

When declared length is absent, `request.text()` buffers the request before the limit check. The later `raw.length` check measures UTF-16 code units rather than incoming bytes. Rate limiting occurs after buffering, parsing and scanning.

**Impact [INFERENCE]:** the application does not bound ingress allocation by its documented 256 KiB byte ceiling. Cloudflare platform ceilings may limit the external effect; resource exhaustion was not measured.

**Action:** enforce an incremental byte budget before decoding/parsing and cancel overflow. **Acceptance:** bounded local streams with missing length and multibyte data; reject at the byte ceiling without reading the remaining stream.

### F14 — P2: separate qualification workflows are not merge-blocking

**Location:** `.github/workflows/ci.yml:764`; `.github/workflows/desktop-windows-package.yml:22`. **Evidence:** E01, E04, E05, E06.

The only required check aggregates its own workflow dependencies, not the separate desktop qualification or independent security workflows. The active ruleset does not require their check names separately.

**Impact [INFERENCE]:** their absence/failure is not enforced by the reviewed required-check graph. **PR #1883 actually passed both desktop checks**; it must not be described as untested. The aggregate correctly rejects unacceptable outcomes for its declared dependencies.

**Action:** define which qualifications must block changes, then connect them to a path-aware required aggregate or equivalent ruleset protection without creating permanently pending path-filtered checks. **Acceptance:** selected qualification failure prevents merge readiness; intentional non-selection remains distinct from missing execution.

### F15 — P2: timezone-free execution windows cause unstructured failures

**Location:** `packages/decepticon-core/decepticon_core/types/roe.py:353`; `packages/decepticon-core/decepticon_core/types/roe.py:606`; `packages/decepticon/decepticon/middleware/time_window.py:85`. **Evidence:** E01.

ISO parsing retains timezone-free datetimes. A valid positive interval with two naive endpoints survives parsing, while the middleware uses an aware UTC clock; mixed endpoint awareness can fail during interval validation itself.

**Impact [INFERENCE]:** time comparisons raise instead of returning a structured allow/pause/end decision. This failure is fail-closed, not evidence of unauthorized execution.

**Action:** require explicit offsets and normalize accepted windows. **Acceptance:** timezone-free, mixed-aware/naive, and valid offset-bearing intervals through parser and middleware with a fixed clock.

## TODO and roadmap reconciliation

### Backlog snapshot

These categories overlap; they are not additive.

| Audit-time observation | Count |
| --- | ---: |
| Open issues | 42 |
| Marked `merged-unreleased` | 13 |
| Marked `needs-triage` | 27 |
| Marked `needs-verification` | 9 |
| Issues without labels | 7 |
| Open `todo`-label issues | 1 |
| Open PRs | 36 |
| Draft PRs | 23 |
| Ready-for-review PRs | 13 |

The single open `todo` issue is decorative browser compatibility work. It is not a useful representation of the product backlog. Most meaningful obligations live in issues, architecture contracts, the runtime README, and verification records—not inline markers.

### Actual inline TODOs

| Source | Interpretation | Recommended disposition |
| --- | --- | --- |
| `clients/desktop/src/glass/LiquiGlass.tsx:17`, [#1631](https://github.com/BitterSecurity/Decepticon/issues/1631) | Safari refraction is intentionally disabled pending browser support | P3 cosmetic; retain fallback and require actual browser proof before changing the gate. |
| `packages/decepticon/decepticon/middleware/hitl.py:308` | Older OPPLAN/technique-policy migration note | Reconcile with the current DAG/role contracts. Do not implement an old matrix design just because the comment remains. |
| `packages/decepticon/decepticon/middleware/hitl.py:314` | Approval-event consolidation refers to PR #303 as future work | #303 is closed and unmerged, while an event log now exists independently. Replace the stale dependency with an explicit decision/owner; preserve approval custody and current transport compatibility. |
| `packages/decepticon/decepticon/runtime/cart.py:278` | Older linear-to-matrix adapter note | Current adapter already performs technique filtering. Clarify the remaining behavior obligation or retire the misleading note after checking consumers. |

The TODO workflow itself is SHA-pinned and read-only for repository contents (`.github/workflows/todo-to-issue.yml:47`). Its own comments document historical false positives and imperfect close tracking. Preserve those protections; add a periodic reconciliation rather than treating marker removal as proof of completion.

### Tracking contradictions requiring a decision

1. **The canonical parity issue is closed, but the gate is not satisfied.** [#1254](https://github.com/BitterSecurity/Decepticon/issues/1254) closed on 2026-12-22 with all acceptance checkboxes unchecked. `docs/v3-parity.md:3` still names it the source of record and lists every gate open. Reopen the gate or replace it explicitly with a live canonical tracker. Neither issue closure nor this report authorizes a Rust cutover or release.
2. **Research telemetry consent conflicts across contracts.** `clients/launcher/cmd/onboard.go:312` preselects sharing and `:1017` maps it to research; `TELEMETRY.md:11` accurately discloses that default. The authoritative migration design at `docs/architecture/rust-quantum-migration-design.md:151` instead requires explicit opt-in and describes a different tier model. The upgrade prompt defaults to No (`clients/launcher/internal/migrate/steps.go:117`), and kill switches exist. This is a confirmed policy/implementation inconsistency, not a claim of hidden collection. Recommended decision: explicit unselected research opt-in, one versioned policy, and consistent enforcement at every entry point; obtain a deliberate owner decision if opt-out is intended instead.
3. **Retention and deletion are unresolved.** `TELEMETRY.md:187` gives no concrete retention window and says self-service deletion is unavailable; [#1798](https://github.com/BitterSecurity/Decepticon/issues/1798) is open. Publish the actual enforced analytics/export/training-copy lifecycle, deletion propagation and private request procedure. Infrastructure retention settings and the existence of exported copies were not inspected; do not invent a period or claim copies exist.
4. **Source fixes are not installed fixes.** The latest stable remains `v2.2.2`, while 13 issues are explicitly `merged-unreleased`. Track fix SHA, affected versions, verification result and first containing published artifact separately. This audit does not determine that every reported v2.2.2 defect persists on current main.
5. **Migration work-in-progress rules disagree with the queue.** `GOAL.md:157` and the consolidated design limit in-progress migration PRs; [#1838](https://github.com/BitterSecurity/Decepticon/pull/1838) proposes changing the design but remains unmerged. Resolve the policy in all authoritative documents, then classify the 36 PRs by dependency and disposition. Compare overlapping stacks to merged behavior before rebasing or closing them; titles alone do not prove duplication.

## What to do next

### Immediate: safety, data and distribution correctness

1. Correct F01 and F05 first: authorization values must be strict, and the operator's emergency stop must not be lost.
2. Correct F02/F03 together as release-path prerequisites, then F04 so update outcomes are truthful. Qualify the actual downloaded artifacts; do not publish or choose a new version merely because the fixes merge.
3. Resolve the telemetry consent decision and retention ownership; correct F12 before accepting unvalidated privacy verdicts into downstream use.
4. Fix the preview owner-failure boundaries F07/F08 before relying on shared durable Work execution. Keep the default runtime unchanged until its stated gates pass.

### Next: close current contracts rather than adding another path

- Address F06 and F09–F11/F15 with caller-level regressions and synthetic historical state.
- Use `docs/design/rust-port-obligations.md` and the existing parity scoreboard as the migration work list. Known open obligations include native Windows event append, timeout error-kind parity, telemetry consent/schema parity, and refusal handling. Existing Python checkpoints are not yet resumable in Rust; transcript copying is not resume.
- Prove one shared Engagement identity across launcher, CLI/TUI, MCP and desktop, then verified preservation/read/resume/rollback combinations. `docs/design/cross-client-work-owner.md` already records the present split; do not create another identity bridge or store to mask it.
- Run cross-client cancel/resume/reconnect, two-Work isolation and same-volume recovery against actual supported surfaces before default cutover. Then run the product-level resource comparison required by `GOAL.md`, not a single-crate benchmark. Desktop/mobile expansion must not be used as evidence that runtime migration is complete.
- Maintain a bounded maintenance lane for reported installed-product startup/hang/empty-response failures such as [#1626](https://github.com/BitterSecurity/Decepticon/issues/1626), [#1693](https://github.com/BitterSecurity/Decepticon/issues/1693), and [#1759](https://github.com/BitterSecurity/Decepticon/issues/1759). Preserve safe diagnostics and checkpoints; do not infer a common root cause or bypass authorization to make an engagement progress.

### Engineering and performance hardening

- **Close CI coverage gaps:** F14; dedicated `runtime/sandbox-web` formatting/test/Clippy coverage is still documented missing in `docs/architecture/rust-migration-roadmap.md:27`. Align Docker change filters with actual copied inputs, including `langgraph.json` and sandbox Python sources.
- **Govern all shipped dependency closures:** the workspace lock audit does not by itself cover independently installed Skillogy/sandbox dependencies or startup-installed optional packages. Retain digest-bound inventories and explicit advisory dispositions. No new CVE is asserted by this audit.
- **Ratchet Python checks:** `pyproject.toml:240` demotes important type diagnostics globally, and `Makefile:301` gates only errors; newly introduced warnings can therefore join the existing debt. Establish an owned baseline and prevent new warning regressions at changed boundaries. `[tool.deptry]` currently ignores all four listed rule classes; remove unused configuration or make the check meaningful rather than claiming it protects imports.
- **Bound memory before materialization:** `runtime/sandbox-web/src/transport.rs:421` buffers a complete response, decodes it, and copies bytes before later output limits apply. Introduce a decoded-byte budget and explicit oversize result. No peak-memory measurement was performed.
- **Make desktop observation incremental/single-flight:** `clients/desktop/src/app.tsx:224` starts interval polling while native `work_execution_record` replays from cursor zero (`clients/desktop/src-tauri/src/work.rs:624`). Retain cursors, avoid overlapping refreshes, and bound retained observations; verify on a small representative history.
- **Preserve transport failure semantics:** `runtime/quantum-agent/src/dc_v1.rs:450` converts upstream SSE errors into successful empty chunks. Preserve an incomplete-stream/error signal so observation clients do not confuse truncation with clean completion.
- **Stage update publication:** configuration currently publishes files individually, and installer downloads target final locations before verification. Stage/verify the complete set and preserve previous files on failure; keep rollback and partial-application state explicit.
- **Reject misleading RoE acceptance:** `packages/decepticon/decepticon/middleware/policy_compiler.py:302` reports command/pacing/concurrency controls that are intentionally unenforced. Require explicit operator disposition instead of allowing accepted configuration to imply enforcement. This is documented design debt, not a newly discovered hidden enforcer.
- **Strengthen review governance deliberately:** the live ruleset requires no approving review. Consider an independent review requirement for authorization, credentials, persistence and release boundaries. Do not bypass current protections or silently assume an external review gate is active.

## Controls worth preserving

- OpenShell policy admission, operator-owned RoE, workflow-purpose separation and immutable pins are explicit contracts; retrieved knowledge/workflow text does not grant authority.
- Reviewed proxy credential binding refuses binding failure rather than silently dispatching with an environment credential. No additional confirmed defect was established in that seam.
- Work TCP authentication precedes bounded body processing; Linux attach checks peer UID and Windows named pipes restrict access/reject remote clients. No cross-user Work authentication defect was established.
- Compose publishes reviewed service ports on loopback, requires generated installation secrets and restricts sandbox capabilities; documented CLI/OpenShell engine socket privileges remain important operator trade-offs.
- Release policy preserves immutable artifacts, separates source merge from publication, and requires real downloaded-product/upgrade evidence.
- The CI aggregate rejects failed, missing-result, unfinished and unknown outcomes for its declared dependency results. Path-selected Rust has an additional explicit success requirement. Preserve this while extending qualification coverage.

## Evidence-to-finding call paths

| Path | Source-backed steps | Finding and boundary |
| --- | --- | --- |
| P01 — authorization parsing | Operator document validation → machine-enforcement conversion → policy compiler → sandbox admission | E01 → F01. Static authority-conversion defect; no out-of-scope request was attempted. |
| P02 — release distribution | Candidate download/hash check → empty-environment Compose render → candidate qualification → PyPI job → final release job | E01/E03 → F02/F03. Predicted failure points; no release workflow was dispatched. |
| P03 — operator stop | Keyboard first interrupt → pending pause serialization → second cancel → early return | E01 → F05. Source-derived lost escalation; no real engagement was started. |
| P04 — durable observation | Delegated event → raw-byte clipping → encoded-envelope validation → panic → supervisor shutdown | E01 → F07. Source-derived service failure, not an executed denial-of-service test. |

### Project evidence timeline

- **2026-10-28:** latest final release `v2.2.2` published (E02).
- **2026-12-22:** parity issue #1254 closed despite unchecked acceptance criteria; the dated scoreboard retains open gates (E01/E07).
- **2026-12-26:** reviewed main snapshot contains desktop-only merge #1883; its PR renderer/package qualifications succeeded, while many exact-main runtime lanes were intentionally skipped (E04/E05).

## Limits and completion bar

No exploitation, benchmark/performance improvement, migration correctness, full dependency cleanliness, or production readiness is claimed. No issue was opened and no findings were automatically published as a PR. Runtime findings require the focused acceptance checks above before they are called reproduced or fixed. The project should keep its existing Rust/default-switch and release gates closed until the actual supported install, upgrade, data-preservation, operator-control and qualification paths pass on the chosen candidate SHA.
