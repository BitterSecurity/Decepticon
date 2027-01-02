# 0027. Assign conversation data ownership

- **Status** — Proposed
- **Date** — 2027-01-02
- **Related** — [saved data](../architecture/repository-layout/data.md),
  [API proposal](0021-expose-dc-v1-beside-compatible-api.md),
  [existing Work records](0023-carry-tui-content-on-work-execution-records.md)

## Context

A saved conversation, a revision of it and text that a user has never
submitted have different owners. A second implementation of conversation
identity in each client makes it hard to agree on which record to display.
Putting unsent text in a shared record would change who could see it.

## Decision

Check Quantum Agent's public contract at the pinned revision first. Prefer
the framework for reusable agent behavior. For a missing rule, ask whether
two unrelated clients would need the same guarantee without knowing any
Decepticon file paths, product settings or display conventions. If so,
propose the rule and a compatibility test in Quantum Agent. When a later
revision already provides it, evaluate that revision before writing a local
replacement. Record the tested revision and the supported data stores.

| Data | Owner | Client responsibility |
| --- | --- | --- |
| Saved Thread identity, page ordering and revision conflict semantics | Quantum Agent | Retain the ID returned by the authorized service within its server and account. Treat a title as a label. |
| Product-specific labels and mappings from earlier local data | Decepticon OSS | Require an explicit mapping and a read-back in the correct account before marking a record as matched. |
| Unsent text and input history | The client that captured them | Preserve local paths, file permissions, conflict copies and offline access. Never publish these values by default. |

A client still checks the scope of the response and validates the returned
revision. An unavailable record must remain distinguishable from an empty
one. The [history examples](../../contracts/history/README.md) cover only
the named cases. They cannot establish equivalence between accounts.

## Consequences

A fix to a shared data guarantee can benefit multiple clients. A framework
change may also require a dependency review and compatibility checks before
OSS can consume it. Record a gap explicitly until those checks pass.
A source directory move alone cannot retire an existing data store.

The TUI composer keys drafts by server URL and engagement. Its key has
no independent account component. Keep unmatched originals intact. Do not
assign a legacy draft to a newly signed-in account based on the title,
server URL or engagement alone. This proposal makes no changes to stored
records or the dependency revision.

## Alternatives considered

Duplicating server-side ordering in each client cannot resolve ties across
pages the client has yet to receive. Moving all local text into Thread
metadata would expose drafts to additional readers and require connectivity
for edits that currently work offline.
