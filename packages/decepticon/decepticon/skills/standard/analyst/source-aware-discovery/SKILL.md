---
name: source-aware-discovery
description: Decide which code locations to keep as separate candidates and which sibling code to sweep during source review. Load when hunting for vulnerabilities in source code.
metadata:
  subdomain: analyst
  when_to_use: "source review, white box, enumerate candidates, call sites, sweep siblings, root control, sink, missed instances"
  upstream_ref: "Adapted from usestrix/strix strix/skills/analysis/source_aware_discovery.md (Apache-2.0)"
---

# Source-Aware Discovery

Source review fails in two ways: many real instances collapse into one candidate,
or the review stops at the loudest issue in a file. This skill covers what to
enumerate. The vulnerability-class playbooks cover exploitation.

Use `pattern-exhaustion` after a vulnerability is confirmed. Use this skill
before that, while you are building the candidate list.

## Keep instances separate

- **One root cause is not one candidate.** If a dangerous helper has six call
  sites and four are reachable, that is four candidates. Each has its own source,
  closest control and line.
- **One route can hold several bugs.** SSRF, file write and missing authorization
  on the same endpoint are separate when the sink, control or impact differs.
- **Keep the wrapper and the shared helper.** The wrapper proves reachability,
  and the helper is where the fix goes.
- **A safe sibling clears only itself.**
- **Label each location** as entrypoint, control, sink or implementation.

## Find the real control

The usual mistake is to anchor on the dramatic sink and miss the broken control.

- When a resolver, allowlist, filter or guard is wrong, that line is the
  candidate. The transport only proves that an attacker can reach it.
- A filter duplicated across packages is one candidate per copy.
- Read the concrete handler or converter, not only the base class. Subclasses
  often split or rebuild input before they call the shared code.
- Branches such as fallback, wildcard, append, move and default value often skip
  the shared validator.

## Sweep the family

When you find one instance, check the rest of its family before moving on:

| Family | Enumerate |
|---|---|
| Deserialization | Every codec and container handler, including ones that recurse into type resolution |
| XML and parsers | Each factory, reader, validator and transformer. A hardening call whose failure is swallowed does not count |
| Archives and restore | Member name, destination join, containment check and write, per entry, including links |
| Filesystem | Each operation separately: restore, export, copy, move, download, config fetch |
| Outbound requests | Each attacker-controlled destination and its redirect handling |
| Command runners | Every argument type and execution mode, including direct-exec branches |
| Query APIs | Syntax and selector operators, including inserts and sort keys |
| Patch and edit APIs | Each operation: add, remove, replace, move, copy, test |
| Authentication state | The line that installs or reuses an identity after a transition |
| SSO and SAML | The validator and the line that selects which assertion is used |
| Self-service updates | The check that compares the request with the stored object, for roles and tenancy too |
| Webhooks and callbacks | Each public endpoint that reads protected data or starts work |

For SSO, check that the object that was validated is the object that is used. A
signature check followed by a separate "first element" lookup is a common bug,
and reading only the validator hides it.

## Inputs that cross a boundary

Stored client, tenant and imported configuration values are attacker-controlled
when they are later rendered, parsed or used for authorization, if there is a
plausible path from a boundary. Do not drop a candidate because the writer is in
another repository, or because the API is deprecated, optional or documented as
dangerous. Record that as a precondition.

## What is worth a candidate

Worth it: authorization bypass, SSRF, traversal, injection with a real sink,
cross-tenant exposure, unprotected state changes and sandbox escape.

Not worth it: "could use more validation" with no path, style complaints, and
cosmetic variants of a candidate you already have.

Continue until no distinct plausible candidate remains. Then report which
families you swept, including the clean ones, and close each candidate with the
`counterevidence` skill.
