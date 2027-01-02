# Runtime-observed HTTP evidence and replay

Status: design for [ADR-0025](../adr/0025-observe-http-evidence-in-the-runtime.md).
No runtime behavior has changed.
Baseline: `main` at `e14ace6`.
Related: #2115, #2140, #2202, #2044, #1254.

This adds two agent tools. [QUALITY_BAR](../QUALITY_BAR.md) allows new public
surface only through an ADR.

## Problem

`verification_status: verified` says that a separate verifier agent judged the
finding. It does not say that anything reached the target. The runtime already
checks that the verifier role wrote the verdict, in this run, under this scope,
and that the evidence files have not changed since
(`search/evidence.rs`, `search/specialist_return.rs`). It never checks where the
evidence came from.

| Path | What the agent controls | Effect |
| --- | --- | --- |
| `validate_workspace_finding` | Both commands and all match patterns | `printf EXPLOITED` with the control `printf DENIED` validates. The opt-in live test in `verification/tests.rs` expects exactly this |
| `capture_http_exchange` | Every request and response byte | The digest proves the record is unchanged, not that the exchange happened. Role inventories do not register this tool in Rust today |
| `record_finding_retest` | Verdict, control text, `environment_comparable` | The agent can declare a finding `fixed` |
| Evidence files | File contents, written from the sandbox | Hashing seals whatever was written |

This is mainly a reliability problem. A model that misreads its own output, or
quotes text it wrote earlier, produces the same record as a real proof.

## Goals

1. For HTTP findings, the runtime sends the requests, reads the responses and
   computes the result. The agent supplies only the request and expectations.
2. The record is stored where no sandbox can write it.
3. A stored proof can be replayed without a model.
4. Reports and clients can tell observed evidence from agent-reported evidence.

## Non-goals

- Intercepting all agent traffic. Exploration stays in Bash and the browser.
- Browser, callback, timing, race, raw-framing and non-HTTP proofs. They stay
  `agent_reported` until each has its own runtime-owned check.
- Deciding whether an observed difference is a vulnerability. The verifier
  still judges mechanism, reachability and impact.
- The Python package path and the Work (desktop) path. See [Work](#work-path).

## Design

```mermaid
flowchart LR
    V[Verifier agent] -->|proof spec| R[Quantum runtime]
    R -->|spec on stdin| P[Probe sandbox]
    P -->|HTTP under RoE policy| T[Target]
    P -->|responses on stdout| R
    R -->|receipt| S[(Host trusted state)]
    R -->|verdict and receipt ID| V
```

### Probe sandbox

Requests come from a second sandbox that the agent has no tool to enter. Running
the probe inside the engagement sandbox is not enough: the agent's Bash runs
there under the same UID and could interfere with the process or its output.

`PublicWebSandbox` already has the needed shape: its own sandbox, one fixed
binary, no engagement files, output returned over the gateway stream, and
identity checks before and after the call. Extract that runner and add a second
user of it.

- **Name:** `dcptp-` plus a digest of the engagement, created on first use.
- **Policy:** start from `compile_openshell_policy` with the approved RoE, so
  every scope check still applies. Then, on each endpoint, drop `protocol`,
  `enforcement` and `access` and set `tls: skip`. Allow only the probe binary.
  The engagement policy cannot be reused: its proxy rewrites requests and can
  answer with its own `403`
  ([measurements](../verification/openshell-probe-boundary-20270102.md)).
- **Scope:** recheck the approved RoE hash before and after each run. If the
  hash, sandbox ID, generation, policy or image changed, discard the result.
- **RoE changes:** follow `sandbox/reconcile.rs`. A network-only change becomes
  a new policy revision in the running sandbox; any other change is refused
  until an operator acts. Give the probe its own owner label, because
  reconciliation keeps one sandbox per `decepticon-engagement` label.

### Probe binary

`decepticon-sandbox-probe` is a small Rust program in `sandbox/tools/probe`. It
reads one JSON spec on stdin and writes one JSON result on stdout.

- It does not follow redirects, retry, keep cookies or run scripts.
- It connects directly and ends TLS itself. It records the certificate hash and
  whether the chain is trusted, but an untrusted certificate is not an error.
- A refused destination is a failed `connect`, never a response.
- Limits: 8 requests per spec, 256 KiB per request body, 256 KiB kept per
  response body, 15 s per request, 90 s in total.
- It reports truncation, transport errors and the peer address it can observe.
- It makes no judgment. The runtime evaluates all expectations.

### Proof spec

```json
{
  "finding_uuid": "…",
  "controls": [
    {
      "request": {"method": "GET", "url": "https://app.example/api/docs/17", "headers": {"Cookie": "…owner…"}},
      "expect": {"status": 200}
    }
  ],
  "proofs": [
    {
      "request": {"method": "GET", "url": "https://app.example/api/docs/17", "headers": {"Cookie": "…other tenant…"}},
      "expect": {"status": 200, "body_contains": ["Q3 draft budget"]}
    }
  ],
  "differs_from": {
    "request": {"method": "GET", "url": "https://app.example/api/docs/17"},
    "expect": {"status": 401}
  }
}
```

- **`controls`** prove that the environment works: the target is up and the
  sessions are valid. At least one is required.
- **`proofs`** show the claimed effect. At least one is required.
- **`differs_from`** is the benign case. The proof's expectations must *not*
  all hold for it. It is required.
- Expectations are `status`, `header_contains` and `body_contains`, all
  literal. There are no regular expressions.
- Unknown fields, duplicate headers and a `Host` that differs from the URL are
  rejected before anything is sent. With TLS passed through, OpenShell no longer
  checks `Host`, so this rule keeps an in-scope address from being used to test
  an out-of-scope site. Virtual host findings stay `agent_reported`.

### Running and deciding

For `GET`, `HEAD` and `OPTIONS`, the runtime sends controls, benign case and
proofs, then repeats the sequence once. Other methods are sent once, because
repeating them may change the target again; the receipt records `repeated: false`.

| Verdict | Condition |
| --- | --- |
| `observed` | Controls hold, proofs hold, and the benign case does not match the proof, in every pass |
| `not_observed` | Controls hold and the proof cleanly fails in every pass |
| `inconclusive` | Anything else |

These cases are always `inconclusive`:

- a control fails, a transport error occurs, or the passes disagree
- an unexpected 429, 502, 503 or 504
- an expectation depends on a truncated part of a body
- the only distinguishing text was sent in the proof request, plainly or in
  URL, HTML or JSON encoding; reflection needs a browser check

A failed control must never become `not_observed`. Otherwise an expired session
would look like a fix.

### Receipts

Store one file per run at `<trusted>/<engagement>/receipts/<uuid>.json`:

- schema version, runtime-generated ID and finding UUID
- run ID, tool call ID and the scope digest already used by the verdict gate
- approved RoE hash, policy hash, sandbox ID, generation and image
- the full spec, every exchange, timestamps and the verdict
- for a replay, the ID of the original receipt

Create files exclusively with mode `0600`, and never update them. The directory
is mounted into the runtime only, next to `approvals/`, and never into a sandbox.
If trusted state is not configured, the tool returns an error. It does not fall
back to `/workspace`.

Receipts contain live session credentials. Tool results, telemetry, reports and
exports therefore get a projection with `Authorization`, `Cookie`, `Set-Cookie`
and known token fields removed. Response text returned to the agent passes
through the existing untrusted-output handling. Receipts follow engagement
deletion; backups that include them need the same protection as credentials.

### Tools

| Tool | Roles | Result |
| --- | --- | --- |
| `verify_http_proof(spec)` | `finding_verifier`, `verifier` | Verdict, receipt ID, bounded responses |
| `replay_http_proof(receipt_id)` | same | New receipt linked to the original |

Replay loads the stored spec. The agent cannot edit it. Replay is refused if the
finding or engagement does not match, or the target left the scope.

If the spec has a method other than `GET`, `HEAD` or `OPTIONS`, replay pauses for
operator approval through the existing HITL path. The request shows the method,
URL and finding. Each approval covers one replay. Without an approval transport,
replay is refused.

`observed` maps to `reproduced`, `not_observed` to `fixed`, and `inconclusive`
stays `inconclusive`. If credentials expired, the control fails and the result is
`inconclusive`; the verifier then runs a new proof with fresh credentials.

### Linking receipts to findings

The verifier adds `evidence_receipts: [<uuid>]` to the finding. When the runtime
imports that edit, it loads each receipt and checks finding, engagement, run,
scope digest and verdict. It then writes a field it owns, next to
`verified_evidence_hashes`:

```yaml
verification_basis: runtime_observed   # or agent_reported
```

- Add the field to the server-owned fields that frontmatter import discards, so
  an agent cannot set it.
- Add `evidence_receipts` to `EVIDENCE_FIELDS`, so changing it after
  verification invalidates the verdict.
- A missing or mismatched receipt gives `agent_reported`, with the reason.

`verified` keeps its meaning, and non-HTTP findings can still be verified. What
changes is that every consumer can see what the verdict rests on:

| Consumer | Change |
| --- | --- |
| Reports and SARIF | Show the basis beside the status |
| `record_finding_retest` | `auto_mark_fixed` requires a replay receipt |
| `validate_workspace_finding` | Result is labelled `agent_reported` |
| Desktop findings panel | Show the basis from the runtime, not only from file metadata |
| `qualifying_findings` | Later: require `runtime_observed` for HTTP findings |

Do not enable the last row at first. It can stop a search from closing, so
measure how often real HTTP findings get a receipt before requiring one.

## What this does not prove

- **Meaning.** A receipt proves an exchange and a difference. A weak
  expectation still proves little, so the verifier's judgment stays necessary.
- **An honest target.** If the agent has already changed the target, it may
  have planted the response. The receipt shows what the target returned.
- **An independent host.** The agent cannot answer the probe from its own
  sandbox, which has no network address. It could still do so from an in-scope
  machine that it already controls.
- **A trusted scope.** The probe enforces the RoE that the runtime reads. Until
  #2140 lands, the Rust runtime reads the workspace copy described in #2115.

## Work path

Leave Work unchanged in this design, for two reasons:

- [Work-owned sandboxes](work-owned-openshell-sandbox.md) allow at most one
  admitted sandbox per approved work. A probe sandbox breaks that invariant.
- A Work run pins its graph revision. New verifier tools change the graph and
  may strand paused runs (#2044).

A follow-up should define a second, role-limited sandbox record in `WorkStore`
and keep receipts in its protected storage. Until then, Work findings are
`agent_reported`.

## Delivery

Each row is one PR within the 400-line, 10-file budget. Row 0 is this change.

| # | Change | Depends on |
| --- | --- | --- |
| 0 | ADR, design and live measurements | |
| 1 | Probe binary, its tests and the image build | 0 |
| 2 | Shared fixed-command runner; public web moves onto it unchanged | 0 |
| 3 | Probe sandbox with the RoE policy and its reconciliation | 1, 2 |
| 4 | Receipt store, launcher directory and Compose mount | #2140 |
| 5 | `verify_http_proof`, verdict logic and verifier prompt | 3, 4 |
| 6 | `verification_basis` on import, in reports and in telemetry | 5 |
| 7 | `replay_http_proof` and receipt-backed retests | 6 |
| 8 | Require receipts for HTTP findings when closing a search | 7 and measured coverage |

### Measured

[Live results](../verification/openshell-probe-boundary-20270102.md) on OpenShell
0.1.15 with Docker confirm byte-for-byte passthrough, refusals without a
response, the binary restriction and isolation between sandboxes. An idle
sandbox from a small image used about 21 MiB and started in about a second.

PR 3 must repeat the fixture with the Decepticon image and with Podman.
`openshell-probe-qualification.yml` reruns it when the gateway changes.

## Acceptance

Use disposable local targets on a live OpenShell stack.

1. A cross-tenant read on a fixture app gives `observed`. After the fixture is
   patched, replay gives `not_observed`.
2. With an expired session, replay gives `inconclusive`.
3. A finding backed only by `printf` output imports as `agent_reported`, as does
   one with an unknown receipt, another finding's receipt or another run's.
4. An agent-written `verification_basis` is discarded.
5. Text reflected from the proof request gives `inconclusive`.
6. An out-of-scope URL, and a redirect to one, produce no request to that host.
7. Changing the RoE during a run discards the result.
8. With trusted state unset or read-only, the tool fails and writes nothing to
   `/workspace`.
9. A `POST` proof is sent once. Its replay sends nothing until an operator
   approves it, and a second replay asks again.
10. Credentials from the spec appear in the receipt only: not in tool output,
    telemetry, reports or exports.
11. Killing the runtime mid-run leaves no receipt that reads as complete.

## Alternatives considered

- **Reject patterns that appear in the command.** Cheap, but writing the text to
  a file or encoding it avoids the check. It would suggest safety it lacks.
- **Record everything through an intercepting proxy.** Covers exploration too,
  but needs certificate handling, attribution and retention for all traffic. It
  can be added later and write the same receipts.
- **Send requests from the runtime process.** Simpler, but target traffic would
  leave from the host side, outside the OpenShell policy.
- **Run the probe in the engagement sandbox.** No second sandbox, but the agent
  shares its UID and could tamper with the result.
- **Keep HTTP inspection on the probe policy.** Receipts would describe the
  proxy's view, and could hold a `403` that the target never sent.
- **Sign records stored in `/workspace`.** Detects edits, but the sandbox could
  still delete or hide them. Host-only storage avoids managing another key.

## Decisions

Agreed on 2027-01-02:

1. Each engagement may have a second sandbox for the probe.
2. #2140, or its trusted-path resolver, lands before the receipt store.
3. A replay that may change the target needs operator approval.
