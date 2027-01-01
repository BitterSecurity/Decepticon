# HITL Approval

> The human-in-the-loop checkpoint that pauses high-impact tool calls
> until the operator approves, denies, or redirects them.

## TL;DR

Autonomous execution on real client infrastructure cannot be
all-or-nothing. Some actions — credential dumping, C2 implant
deployment, pushing detection rules to a production SIEM, destructive
operations — need a human stop-the-line gate. `HITLApprovalMiddleware`
intercepts tool calls that match a declarative policy, pauses the run,
and applies the operator's decision.

It is **opt-in and off by default**: the slot factory returns nothing
unless `DECEPTICON_HITL__ENABLED` is truthy, so default engagements never
freeze waiting on a human.

Source of record for source Quantum:
[`runtime/quantum-agent/src/hitl.rs`](../../runtime/quantum-agent/src/hitl.rs).
The Python package path still uses
[`middleware/hitl.py`](../../packages/decepticon/decepticon/middleware/hitl.py)
and
[`agents/middleware_slots.py`](../../packages/decepticon/decepticon/agents/middleware_slots.py).

## Enabling it

`DECEPTICON_HITL__ENABLED` controls the slot. Any value other than the
falsy set — `""`, `0`, `false`, `no`, `off` (case-insensitive) — enables
the gate. When enabled, the factory builds the middleware with
`DEFAULT_HIGH_IMPACT_POLICY`, `transport=None`, the engagement id from
`DECEPTICON_ENGAGEMENT_ID` (default `default-engagement`), and the
agent's role as `agent_name`.

With `transport=None`, the Python middleware resolves a transport **per
request** from `state["workspace_path"]` (falling back to
`DECEPTICON_WORKSPACE_PATH`, then `/workspace`). On that Python path, the
request's `engagement_name` state also takes precedence over the build-time
`DECEPTICON_ENGAGEMENT_ID` fallback. Source Quantum `hitl.rs` writes the
build-time `DECEPTICON_ENGAGEMENT_ID` value only. The resolved transport is
a [`FileBackedApprovalTransport`](#transports) writing
`<approvals-dir>/requests.jsonl` and `<approvals-dir>/decisions.jsonl`.
When trusted state is configured (`DECEPTICON_TRUSTED_STATE_ROOT` or
`DECEPTICON_TRUSTED_STATE_DIR`, as the launcher and Compose wire by default),
`<approvals-dir>` is the host-only `approvals/` directory inside the
engagement's trusted state (not the sandbox-writable workspace) so the model
and sandbox cannot self-approve; without trusted state the legacy
`<workspace>/approvals` path is used. The OSS installer does not ship a
web dashboard. Per-request resolution matters because the standard graphs are
built once at import, but a long-lived server serves many engagements.

## Policy rules

A policy is a list of `ApprovalPolicyRule`. Each rule MUST set
`technique_tag` and/or `tool_pattern` (at least one):

| Field | Default | Meaning |
|-------|---------|---------|
| `technique_tag` | `None` | ATT&CK technique id (e.g. `T1003`); matched against the active objective's `technique_id`/`mitre`. |
| `tool_pattern` | `None` | Regex matched against the tool name with `re.search`. |
| `timeout_seconds` | `300.0` | How long to wait for an operator decision. |
| `default_on_timeout` | `"deny"` | Action applied when no decision arrives in time. |
| `reason` | `""` | Human-readable justification surfaced in the request. |
| `audit_only` | `False` | Record the call and run it immediately, without waiting for a decision. |

Resolution checks each rule in order: a technique-tag match (when the
objective carries a tag) wins, otherwise a tool-pattern regex match. The
first matching rule applies; a tool call matching no rule passes straight
through.

## The default policy

`DEFAULT_HIGH_IMPACT_POLICY` ships these rules:

| Match | Timeout | On timeout | Why |
|-------|---------|-----------|-----|
| `T1003` (OS Credential Dumping) | 300 s | deny | Credential dumping needs operator approval. |
| `T1486` (Data Encrypted for Impact) | 600 s | deny | Destructive operation. |
| `T1485` (Data Destruction) | 600 s | deny | Destructive operation. |
| tool `^(sliver_implant\|sliver_generate\|c2_deploy)` | 300 s | deny | C2 implant deployment needs explicit approval. |
| tool `^(sigma_to\|yara_to)_` | 180 s | deny | Pushing detection rules to production SIEM/EDR needs approval. |
| tool `^bash$` | none (`audit_only`) | — | Informational — bash invocation logged for audit only. |

The `bash` rule is `audit_only`: the call is recorded and runs at once.
Its record has `"kind": "approval_audit"` instead of `"approval_request"`,
so operator UIs do not list it as pending. If the record cannot be written,
the call does not run.

## Approval flow

On a matching tool call the middleware:

1. **Builds** an `ApprovalRequest` — `request_id` (UUID), engagement and
   agent names, tool name, the tool args with secret keys redacted to
   `***REDACTED***`, the matched rule, and a reason.
2. **Submits** it via `transport.submit(request)`. An `audit_only` rule
   then runs the tool and skips the remaining steps.
3. **Waits** with `transport.wait_for_decision(request_id, timeout)` up to
   the rule's `timeout_seconds`.
4. **Applies** the decision:
   - `allow` → pass through to the inner handler.
   - `deny` → return an error `ToolMessage` explaining the denial.
   - `redirect` → run the operator-supplied `redirect_args` instead.
   - no response within the timeout → fall back to the rule's
     `default_on_timeout` (deny for safety).

Secret redaction masks the value of any argument whose name looks like a
secret (`db_password`, `accessToken`, `api_key`, `authorization`, `cookie`,
and similar). Inside text such as a shell command it also masks common
credential forms: `password=...`, `--token ...`, `mysql -p...`,
`user:password@host`, `Authorization` and `Cookie` headers, private keys,
and well-known token formats. Matching inside text is best effort: a secret
in an unrecognised form (`echo hunter2 | sudo -S id`) is still written, so
treat the `approvals/` directory as sensitive.

### Stack ordering

HITL sits after `engagement-context` and `time-window`. Operator approval
cannot widen OpenShell network scope or the RoE time windows. This is
defense in depth: see [RoE Machine Enforcement](./roe-machine-enforcement.md).

## Transports

The middleware does not hardcode any event-log format; it talks to an
`ApprovalTransport` (a `submit` + `wait_for_decision` protocol).

- **`InProcessApprovalTransport`** — in-memory queue for tests and
  single-process UIs. Operator code calls `provide_decision` to unblock a
  pending request.
- **`FileBackedApprovalTransport`** — append-only JSONL queue. Writes
  `approval_request` and `approval_audit` records to `requests.jsonl`; tails `decisions.jsonl`
  for matching `approval_decision` records keyed by `request_id`. This is
  the transport the default factory resolves per workspace.

For the Rust runtime, a configured `DECEPTICON_TRUSTED_STATE_ROOT` or
`DECEPTICON_TRUSTED_STATE_DIR` redirects approval requests and decisions to
that engagement's host-owned `approvals/` directory. An invalid binding or
unwritable trusted directory refuses a gated call, including an audit-only
call. A launcher-bound process rejects missing trusted state and conflicting
workspace labels. Only unbound processes with both settings absent retain
the legacy workspace queue. The
trusted directory must not be mounted into an agent-writable sandbox. The
launcher provisions it and Compose mounts the approvals directory read-write
under a read-only trusted root ([#2200](https://github.com/BitterSecurity/Decepticon/pull/2200)).

## See also

- [Security Controls](./security-controls.md) — the runtime-guard
  knob/default table, including `DECEPTICON_HITL__ENABLED`.
- [RoE Machine Enforcement](./roe-machine-enforcement.md) — network scope
  (OpenShell policy) and execution time windows; operator approval cannot
  widen either.
- [Threat Model](./decepticon-threat-model.md) — HITL as the
  operator-approval control.
