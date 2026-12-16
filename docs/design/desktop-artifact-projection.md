# Desktop artifact result projection

The claimed desktop Quantum run owns one protected checkpoint thread and one admitted OpenShell sandbox. Artifact tools publish immutable revisions in that sandbox. At successful graph completion, the host reads the final checkpoint, requires no pending nodes, and parses its bounded artifact registry. A registry with committed revisions must report successful materialization.

The WorkStore validates every committed revision's identity, order, previous hash, content hash, rendered Markdown and path. It saves the revision history, a Finding event for each latest finding, and the completed status in one SQLite transaction tied to the claimed generation. A failure leaves the run needing attention without partial result events. An ambiguous retry reads the stored run state; it never repeats target-facing tools automatically.

The current artifact model has no independent evidence identity or verified evidence provenance. The UI receives real Finding records from this projection; Evidence events require a later evidence model and validation path.
