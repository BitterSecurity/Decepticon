# 0026. Pass address scopes through OpenShell unread

- **Status:** Proposed
- **Date:** 2027-01-02
- **Related:** #2452, [measurements](../verification/openshell-probe-boundary-20270102.md), [RoE boundary design](../design/2026-11-03-roe-openshell-boundary.md)

## Context

OpenShell ends TLS and parses HTTP for every request that an engagement sandbox
sends. It normalizes `/a/../b`, drops `/a%2Fb`, removes hop-by-hop headers,
refuses certificates it does not trust, and answers other `Host` values with its
own `403`. The agent can rule out a vulnerability without having tested it.

Inspection also enforces scope: for an approved hostname, `Host` must match the
approval. This matters on shared infrastructure, where one address serves many
sites. An approved IP address or range names no hostname, so there is nothing of
this kind to enforce.

## Decision

Endpoints for approved addresses and ranges set `tls: skip` and no request
protocol. OpenShell decides whether a program may connect, then relays the bytes
unread. Endpoints for approved hostnames and wildcards stay inspected.

## Consequences

- **Easier:** a target approved by address receives what the agent sent, and
  every response comes from the target.
- **Unchanged:** targets approved by hostname keep the problems above. #2452 stays
  open for them.
- **Harder:** the same target behaves differently depending on how it was
  approved.
- **Given up:** OpenShell's request logs for traffic to approved addresses.
  Connection logs remain.
- **Migration:** the policy hash changes for scopes with an address or range. A
  running sandbox accepts the new policy in place, which was checked with the
  OpenShell CLI. The Python package path creates a new sandbox, as for any policy
  change. A Work approved earlier with such a scope is refused until its RoE is
  approved again, because its approval names the old hash. The last two were not
  checked on a live gateway.

## Threat model

Destination addresses, ports, binaries, default deny and the built-in loopback,
link-local and metadata denials are unchanged. They apply before any byte is
relayed.

A hostname scope keeps its boundary. OpenShell refuses another `Host`, also when
an approved range covers the same address, and refuses connections to the address
itself when only the hostname is approved.

An address scope lets a request name any site on that address. OpenShell refused
that before, unless `Host` was the address itself. The approval covers the whole
address, so this does not reach a destination that nobody approved. An operator
who means one site on a shared address should approve its hostname instead.

## Alternatives considered

- **Pass hostnames through as well:** rejected because OpenShell would no longer
  compare `Host` or the TLS server name with the approval.
- **Keep inspection and set `allow_encoded_slash`:** rejected because it fixes
  only one of the changes above.
- **Check hostnames without rewriting requests:** the full fix for #2452. OpenShell
  0.1.15 has no such mode, so it needs an upstream change or our own proxy.
