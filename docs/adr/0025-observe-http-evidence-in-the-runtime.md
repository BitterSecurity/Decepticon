# 0025. Observe HTTP evidence in the runtime

- **Status:** Proposed
- **Date:** 2027-01-02
- **Related:** [design](../design/2027-01-02-runtime-observed-evidence.md), [measurements](../verification/openshell-probe-boundary-20270102.md), [ADR-0020](0020-public-web-openshell-boundary.md), #2115, #2140, #2044

## Context

A finding marked `verified` records a verifier agent's judgment. The runtime
checks who wrote the verdict and that the evidence files are unchanged, but not
where the evidence came from. The agent supplies the commands, the match patterns
and the files, so output that never involved the target can support a verdict.

Evidence produced by the agent's own shell cannot settle this. The shell shares
a UID and filesystem with anything else in the engagement sandbox.

## Decision

For HTTP findings, the runtime sends the requests and decides the result.

1. Requests run in a separate probe sandbox, one per engagement. The agent has
   no tool that enters it. It runs one fixed binary under the approved RoE.
2. The probe policy has the destinations of the engagement policy, but passes
   TLS through and does no HTTP inspection. Only the probe binary may connect.
3. The runtime stores each run as a receipt in host trusted state, which no
   sandbox mounts.
4. A runtime-owned `verification_basis` field says whether a finding rests on a
   receipt (`runtime_observed`) or on the agent (`agent_reported`).
5. A stored proof can be replayed without a model. A replay that may change the
   target needs operator approval each time.

The trusted-state reader in #2140 lands first. Work runs keep their current
behavior until `WorkStore` can record a second sandbox.

## Consequences

- **Easier:** telling an observed result from a reported one, and confirming a
  fix without a model.
- **Harder:** each engagement that verifies an HTTP finding has a second sandbox
  and a second policy to keep in step with the RoE.
- **Given up:** OpenShell's HTTP checks on probe traffic. Destinations, ports and
  the binary stay enforced. The probe itself rejects a `Host` header that differs
  from the URL, because the proxy no longer does.
- **Migration:** none. Existing findings read as `agent_reported`.

## Alternatives considered

- **Probe inside the engagement sandbox:** rejected because the agent's shell
  could alter the result.
- **Requests from the runtime process:** rejected because target traffic would
  bypass the OpenShell policy.
- **Reuse the engagement policy unchanged:** rejected after measurement. Its
  proxy rewrites requests and can answer in the target's place, so a receipt
  could record a response that the target never sent.
- **Reject output that echoes the command:** rejected because writing the text
  to a file first avoids the check.
