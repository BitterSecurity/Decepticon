# Operator speed: scan profiles, direct scanning, mass-scan, and a faster CLI

- **Status:** Proposed (implementation on `feat/operator-speed-massscan-ui`)
- **Date:** 2026-12-18
- **Scope:** `decepticon_core.types.roe`, `decepticon.roe_materialization`, `decepticon.tools.research._roe_gate`, new `decepticon.tools.network.{targets,tools}`, `decepticon.middleware.hitl` + `middleware_slots`, `decepticon.cli.scan`, recon prompt, `clients/cli` slash commands, `docs/cli-reference.md`.

## Summary

Decepticon is fail-closed everywhere (issue #1446 hardened this), but the same
machinery that keeps the operator safe also makes *simple* work slow:

1. Host-egress tools refuse any address that is not literally in
   `plan/roe.json:machine_enforcement.in_scope` — even when the operator just
   typed that address into the chat and wants it scanned.
2. There is no first-class scanning tool surface: agents scan through `bash`
   + nmap in the sandbox, one host at a time, and there is no mass-scan
   primitive (CIDR sweep / host list / target file).
3. When `DECEPTICON_HITL__ENABLED` is on, every `bash` call is gated behind a
   120-second informational approval wait (default-on-timeout allow) — a
   confirmation for the most common, mostly-read-only operation.
4. The TUI has no commands for scanning, guardrail posture, or the automation
   that already exists headlessly (`decepticon-cli schedule`,
   `time-window-resume --watch`).

This spec adds an explicit **scan guardrail profile** (strict / standard /
unrestricted), a direct **scan tool surface** (`scan_targets`, `mass_scan`)
with a target-spec grammar and bounded expansion, creation-time opt-ins for
sensitive TLDs / cloud metadata, a **minimal HITL policy** that stops gating
`bash`, prompt wording so the agent proceeds on operator-supplied targets, and
new TUI commands (`/scan`, `/sweep`, `/profile`, `/scope show|add`,
automation exposure).

## Non-goals

- No change to the fail-closed default for stock flows: an engagement without
  a provisioned RoE still refuses egress under the default `standard` profile.
- No change to the OpenShell kernel policy semantics; the compiler already
  honours `allow_cloud_metadata` / `allow_sensitive_tlds`.
- No auto-widening of scope: `unrestricted` is an explicit operator action per
  session (env or flag), never an agent decision. Explicit `out_of_scope`
  entries and cloud-metadata destinations are never bypassed by the profile.

## Problem map (current friction, with enforcement points)

| Friction | Where | Today |
|---|---|---|
| Operator says "scan 10.0.0.5" mid-engagement; host tools refuse `NOT_IN_SCOPE` | `tools/research/_roe_gate.check_roe` → `evaluate_target` | refuse |
| No scan tool; agent must compose bash nmap | `agents/standard/recon.py` `_STANDARD_TOOLS` | nmap via bash only |
| No mass-scan primitive | — | — |
| `bash` gated 120 s per call when HITL enabled | `middleware/hitl.py` `DEFAULT_HIGH_IMPACT_POLICY` last rule | informational wait |
| Sensitive TLD / cloud metadata targets require scope flags | `types/roe.py` defaults | refuse unless RoE flags |
| TUI has no scan/scope/profile/automation commands | `clients/cli/src/commands/registry.ts` | — |

## Design

### A. Scan guardrail profile

One session-level knob controls how *host-side* gated tools treat
operator-supplied-but-unscoped addresses. Three levels:

| Level | `NOT_IN_SCOPE` | `SENSITIVE_TLD` | `ROE_CONFIG_MISSING` | `FORBIDDEN_DESTINATION` (cloud metadata) | explicit `out_of_scope` |
|---|---|---|---|---|---|
| `strict` | refuse | refuse | refuse | refuse | refuse |
| `standard` (default) | refuse | refuse | refuse | refuse | refuse |
| `unrestricted` | **allow** | **allow** | **allow** | refuse (unless RoE `allow_cloud_metadata`) | refuse |

- `strict` exists to *pin* a session: a wrapper can set
  `DECEPTICON_SCAN_PROFILE=strict` so a tool call cannot escalate with a
  per-call `profile="unrestricted"` argument.
- Resolution order: per-tool-call argument → `DECEPTICON_SCAN_PROFILE` env →
  `standard`. An unknown env value logs a warning and degrades to `standard`
  (fail-closed), never to `unrestricted`.
- Implementation lives in `decepticon/tools/research/_roe_gate.py` — the one
  shared host-egress gate. `check_roe()` and `gated_get()` apply the profile
  so redirect hops behave identically to the initial request. Every bypass is
  logged with the original reason code (audit trail preserved via
  `EventLogMiddleware`).

### B. Direct scan tool surface

New module `decepticon/tools/network/tools.py` exposing LangChain tools:

- `scan_targets(targets, ports=None, concurrency=200, timeout=2.0,
  profile=None)` — TCP connect scan (banner grab) of one or more hosts,
  RoE-gated per host through the profile. Compact JSON result: per-target
  verdict + open ports.
- `mass_scan(targets, ports=None, max_hosts=256, concurrency=500, rate_delay_ms=0,
  profile=None, force=False)` — expands CIDRs / IP ranges / lists / `@file`
  targets, refuses expansions above `max_hosts` unless `force=true`, then
  scans concurrently with a semaphore and optional inter-request delay
  (honours RoE pacing when the RoE sets `min_inter_request_delay_ms`).
  Result: summary counts + per-host open ports + refused hosts with reasons.

Both tools evaluate each host before any socket is opened and record the
verdict in the result (`allowed` / `refused` with `reason_code`), so
mass-scans report *why* a host was skipped instead of failing silently.

Target grammar (`decepticon/tools/network/targets.py`):

```
target       := spec ("," | whitespace | newline  spec)*
spec         := url | host | cidr | ip-range | "@file"
ip-range     := ip "-" ip          # inclusive, bounded by max_hosts
cidr         :: ipaddress.ip_network (strict=False)
"@file"      := one spec per line, "#" comments allowed
```

Expansion is deduped and order-preserving; hosts (not URLs) are what reach the
scanner; URL forms collapse to their hostname via
`decepticon_core.types.roe.normalize_scope_target` (one normalization, no
second parser).

Registration: recon's `_STANDARD_TOOLS` gains both tools (recon is the
scanning specialist). Registration is additive; plugin overrides are
unaffected.

### C. Creation-time opt-ins reach both enforcement points

`build_engagement_roe()` gains optional keyword arguments
`allow_sensitive_tlds: bool = False` and `allow_cloud_metadata: bool = False`.
When set, the emitted `machine_enforcement` block carries the same keys —
output is byte-identical to today when unset. `materialize_engagement_roe`
and `provision_engagement` pass them through, and `decepticon-cli scan` grows
`--allow-sensitive-tlds` / `--allow-cloud-metadata`. Because the policy
compiler already consults `effective_forbidden_destinations()` and the
sensitive-TLD set, a scope that includes `.gov` compiles cleanly and the
host-side gate allows it — no profile bypass needed for a *scoped* target.

### D. HITL: stop gating simple stuff

- Remove the `^bash$` informational rule from `DEFAULT_HIGH_IMPACT_POLICY`
  (bash stays audited by `EventLogMiddleware`; it is not a destructive
  operation). The default policy keeps T1003, T1485, T1486, C2 deploy, SIEM/EDR
  push.
- Add `MINIMAL_HIGH_IMPACT_POLICY` (destructive ops + C2 deploy only) and
  `DECEPTICON_HITL__POLICY` ∈ {`default`, `minimal`} resolved in
  `middleware_slots._make_hitl`. `minimal` is the operator-speed posture:
  credential dumping and detection-rule pushes stop prompting, only truly
  destructive / irreversible actions wait.
- `DECEPTICON_HITL__ENABLED=0` still disables HITL entirely (unchanged).

### E. Prompt changes (recon)

- `<SCOPE>`: operator-supplied targets for the dispatched objective are
  pre-authorized; the agent proceeds without asking. Ask only before
  destructive actions or for assets that are neither supplied nor in the RoE.
- `<ENVIRONMENT>` documents `scan_targets` / `mass_scan`, the `profile`
  argument, and mass-scan discipline (cap, pace, dedupe) so the model prefers
  the tool surface over hand-rolled bash nmap for straightforward scans.

### F. TUI (clients/cli)

New slash commands (registered in `registry.ts`, grouped in `help.ts`):

| Command | Behaviour |
|---|---|
| `/scan <targets...> [--ports <spec>] [--profile <p>]` | Composes a scan instruction and submits it to the agent (`context.submit`) — zero new agent plumbing; the agent uses the new tools. Refuses when no engagement workspace is bound. |
| `/sweep <cidr-or-list> [--ports <spec>] [--max-hosts N]` | `/scan` with `--mass` semantics: explicit bounded expansion wording in the composed prompt. Alias `masscan`. |
| `/profile [strict\|standard\|unrestricted]` | Show or set the session scan profile used by `/scan` and `/sweep`; module-scoped session state; default `standard`. |
| `/scope show` | Render the current `plan/roe.json:machine_enforcement` (in_scope / out_of_scope / flags) read-only. |
| `/scope add <targets>` | Append normalized targets to `in_scope` via `mutateWorkspace` — no `--confirm` (simple, reversible operation; the event log records exactly what was added). `/scope import` keeps its `--confirm`. |

- `help.ts`: new categories `Scanning` (`scan`, `sweep`, `profile`) and
  `Automation` (`schedule`), plus worked examples.
- No footer/REPL plumbing changes — profile is visible via `/profile` and in
  every scan command's system event.

### G. Automation

- Headless scan gains: `--targets-file <path>`, `--ports <spec>`, `--mass`,
  `--max-hosts N`, `--profile <name>`, `--allow-sensitive-tlds`,
  `--allow-cloud-metadata`. `--profile unrestricted` also stamps the profile
  into `scan_scope` so the dispatched orchestrator instructs the tools to scan
  operator-supplied targets without scope refusals.
- Existing automation surfaces stay authoritative and are now discoverable:
  `decepticon-cli schedule create|list|delete` (cron campaigns) and
  `decepticon-cli time-window-resume --watch` (auto-resume inside the RoE
  window) are documented together in the spec and linked from
  `docs/cli-reference.md`.

## Security invariants preserved

1. **Fail-closed stock flows.** Default profile is `standard`; unconfigured or
   empty RoE still refuses. Tests in `test_roe_fail_closed.py` /
   `test_research_roe_fail_closed.py` must keep passing unchanged.
2. **Explicit-only escalation.** `unrestricted` requires an operator action:
   env at server/CLI start, CLI `--profile` flag, or a tool argument the agent
   only obtains from the operator's instructions (the recon prompt forbids the
   agent from choosing `unrestricted` on its own).
3. **Cloud metadata is never profile-bypassable.** Scanning
   `169.254.169.254` / IMDS remains refused unless the RoE itself sets
   `allow_cloud_metadata: true`.
4. **Explicit denials win.** `out_of_scope` entries refuse under every
   profile.
5. **Audit trail.** Every profile bypass logs the original decision code; the
   event log records scan invocations like any other tool call.
6. **Mass-scan bounds.** Expansion is capped (`max_hosts`, default 256, hard
   ceiling 65 536); exceeding it requires `force=true`, so a fat-fingered
   `0.0.0.0/0` fails loudly instead of scanning the internet.

## Test plan

Python (`packages/decepticon/tests/unit`, `packages/decepticon-core/tests`):

- `core`: `build_engagement_roe` flags passthrough (default output unchanged —
  golden vectors untouched; new keys only when flags set).
- `research`: `_roe_gate` profile matrix — `standard` refuses
  `NOT_IN_SCOPE`/`SENSITIVE_TLD`/`ROE_CONFIG_MISSING`; `unrestricted` allows
  the three, keeps `FORBIDDEN_DESTINATION` and `OUT_OF_SCOPE`; `strict` pins
  against per-call escalation; unknown env value degrades to `standard`.
- `tools/network/targets.py`: grammar (CIDR, range, lists, `@file`, dedupe,
  cap), URL collapse.
- `tools/network/tools.py`: refusal dicts under `standard`; unrestricted
  bypass; mass cap refusal; result shape; RoE pacing knobs consumed.
- `cli/scan`: new flags parse; `--targets-file` feeds targets; profile/allow
  flags reach `provision_engagement`; `scan_scope` carries the profile.
- HITL: default policy no longer contains `^bash$`; `minimal` policy keeps
  T1485/T1486 + C2; `_make_hitl` honours `DECEPTICON_HITL__POLICY`.

TypeScript (`clients/cli`): command tests for `scan`, `sweep`, `profile`,
`scope show/add` (local fixtures, no live server), registry inclusion.

## Alternatives considered

- **Auto-add operator chat targets to the RoE on the fly.** Rejected: silent
  scope widening is exactly what the RoE unification design removed;
  kernel policy re-materialization per message is invasive.
- **Per-tool allowlists instead of a profile.** More code paths, same trust
  decision, harder to audit — one knob is auditable.
- **Removing HITL's bash rule entirely from `minimal` only.** Chosen: the
  default policy also drops it; a 120-second informational wait per shell call
  is a confirmation the operator never asked for, and bash remains fully
  audit-logged.

## Compatibility

- `DEFAULT_HIGH_IMPACT_POLICY` keeps its name and T1003/C2/SIEM rules; the
  bash rule removal is observable only while HITL is explicitly enabled.
- `build_engagement_roe` gains optional kwargs with defaults that keep the
  generated document byte-identical for existing callers.
- New tools are additive to recon's tool registry; other agents are unchanged.
- New CLI flags are additive; existing flags and exit codes unchanged.
