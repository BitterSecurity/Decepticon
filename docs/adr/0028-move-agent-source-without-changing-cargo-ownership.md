# Move agent source without changing Cargo ownership

Status: Accepted

## Context

Before this move, the Decepticon agent implementation sat at
`runtime/quantum-agent`, outside the `crates/` product source boundary. Its
Cargo package, lockfile, binary names and Work graph inventory are already
used by builds and stored runs.
The inventory includes the agent's raw Cargo manifest and lockfile bytes.
Moving files and consolidating Cargo workspaces in one change would make it
hard to distinguish a source path mistake from a dependency or saved-run
compatibility change.

## Decision

Move the complete source directory to `crates/agent` without changing its
package identity, manifest, lockfile, Work graph inventory or pin. Exclude
`crates/agent` explicitly from the root virtual Cargo workspace. Update
build contexts, development commands, CI filters, active source references,
tests and current documentation to use the new path. Keep existing binary,
image and service names. Qualify a shared root Cargo workspace separately,
including saved-run compatibility, before changing manifest or lockfile bytes.

This is an interim source ownership stage, not a public package rename or
an agent behavior change.

## Consequences

The agent source is colocated with other product Rust code, and the root
workspace check still does not compile the agent. CI must run its independent
Cargo manifest and lockfile explicitly. Relative source paths retain their
depth. A future workspace consolidation must account for dependency feature
unification, graph pin changes and saved-run resume before it is accepted.

## Alternatives considered

- Join the root Cargo workspace in this move: the agent lockfile and Work
  graph inputs would change before their compatibility is qualified.
- Keep the source under `runtime/`: this retains the split product source
  ownership that the repository layout plan is resolving.
