---
name: stride-threat-model
description: "STRIDE threat modeling per system element and trust boundary — spoofing, tampering, repudiation, information disclosure, denial of service, elevation of privilege."
metadata:
  skillogy:
    version: 1
  subdomain: planning
  when_to_use: "STRIDE, threat model, threat modeling, trust boundary, system decomposition, per-element threats, security architecture review"
  tags: stride, threat-modeling, planning, trust-boundaries
  upstream_ref: "Soundwave planning — STRIDE per-element threat model"
---

# STRIDE Threat Model

STRIDE turns a system description into a structured list of threats. Apply it
per element and per trust boundary, then hand the result to Soundwave planning
as planning input. This skill is knowledge only: it does not authorize targets,
testing, or scope changes.

## When to Use

- The operator or the selected planning workflow requests a threat model for the system under discussion. For ordinary CONOPS/OPPLAN work that does not ask for one, do not treat STRIDE as a prerequisite step.
- The operator supplies an architecture, data-flow diagram, or asset list.
- You need to explain which threats a proposed engagement should exercise.

## Workflow

### Step 1: Decompose the system

List every element and label its type:

| Element Type | Examples |
|---|---|
| External entity | User, partner API, attacker infrastructure |
| Process | Web server, auth service, worker, LLM call path |
| Data store | Database, object bucket, secrets vault, log sink |
| Data flow | HTTPS request, queue message, file sync, DNS query |

Mark every boundary between trust zones: internet to DMZ, DMZ to internal,
service to database, tenant to tenant, container to host.

### Step 2: Apply STRIDE per element

| Element | Spoofing | Tampering | Repudiation | Information Disclosure | Denial of Service | Elevation of Privilege |
|---|---|---|---|---|---|---|
| External entity | Stolen credentials or forged identity | Modified client input | Denied actions | Leaked session or token | Flood from client | Unauthorized role claim |
| Process | Token forgery, session fixation | Request or code tampering | Missing audit log | Error or debug leakage | Resource exhaustion | Unchecked input or deserialization |
| Data store | Shared or default credentials | Direct or backup modification | No write audit trail | Unencrypted data or over-broad read | Storage or connection exhaustion | Weak access control on data |
| Data flow | Message or sender spoofing | In-transit modification | Unlogged transfer | Eavesdropping or interception | Flow saturation | Replay or injected privileged message |

### Step 3: Record threats with evidence and scope

For each threat, list:

1. **Element** and its trust boundary.
2. **STRIDE category**.
3. **Concrete threat** in one sentence.
4. **Candidate MITRE ATT&CK technique** (for example T1190, T1078).
5. **Verification idea** — what would prove the threat is real or blocked.
6. **Evidence source** — diagram, config, interview answer, or `unknown`.

### Step 4: Check against RoE

The threat model must respect the confirmed RoE. Read `plan/roe.json` when it
exists and never let the model expand scope:

| RoE Constraint | Threat-Model Effect |
|---|---|
| External scope only | Keep internal and data-store threats as assumptions, not tests |
| No social engineering | List T1566 threats as out-of-scope unless explicitly approved |
| Time window limited | Group threats into testable now vs later |
| No production data reads | Mark disclosure threats as verify-by-configuration only |

When the RoE and the architecture disagree, ask the operator through
`ask_user_question` instead of assuming authorization. A skill never grants
scope or approval.

### Step 5: Output into CONOPS

Write the threat model into `plan/conops.json` — the Soundwave WORKFLOW
contract keeps the threat model inside CONOPS, which downstream agents
read; a separate Markdown file is invisible to them. Preserve existing
CONOPS fields and update only:

- `threat_actors`: one entry per threat actor your analysis identifies
  (name/archetype, sophistication, motivation), carrying its candidate
  ATT&CK techniques as entry properties (`initial_access` for the access
  technique, `ttps` for the rest). Techniques live on the entries, not in
  this skill's frontmatter — skill-level `IMPLEMENTS` edges would pollute
  retrieval for every engagement.
- `attack_narrative`: the per-element threats (element, trust boundary,
  STRIDE category, concrete threat, candidate technique, verification
  idea, evidence source or `unknown`) summarized in story form.

Do not create `plan/threat-model.md`. Do not invent assets, endpoints, or
evidence. If an input is missing, mark the threat `unknown` and ask.

## Worked Example: Customer Login Flow

Elements: browser (external entity), web app (process), auth service
(process), session store (data store), HTTPS login request (data flow).
Trust boundaries: internet/DMZ before web app; app/session store inside DMZ.

| Element | Category | Threat | Technique | Verification |
|---|---|---|---|---|
| Browser -> web app | Spoofing | Credential stuffing with leaked passwords | T1110.004 | Check rate limit and MFA policy |
| Browser -> web app | Spoofing | Session reuse with a stolen valid account | T1078 | Confirm MFA and session binding in scope |
| Web app | Tampering | Mass-assignment changes account role on profile update | T1190 | Review input binding and role checks |
| Auth service | Repudiation | Login failures not logged with source identity | — | Inspect audit log fields |
| Session store | Information disclosure | Session tokens stored unencrypted at rest | T1539 | Check store configuration |
| Login flow | Denial of service | Unbounded password hash queue | T1499 | Check worker queue limits |
| Web app | Elevation of privilege | Admin route trusts client-supplied role header | T1078 | Test with a non-admin session in scope |

## Boundaries

- This skill plans and explains threats. It does not run tools or probes.
- Scope, authorization, and timing come only from the confirmed RoE
  (`plan/roe.json`) and the operator.
