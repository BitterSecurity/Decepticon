# Work RoE proposal and approval boundary

Status: implementation in progress. The current unit stores typed draft candidates and prevents the legacy launcher from starting desktop-managed works. It does not approve a candidate or publish `plan/roe.json`.

The service owns a `ScopeDraft` with client, authorization reference, dates, testing window, engagement type, targets, exclusions, allowed windows and action limits. It serializes the reviewed RoE deterministically, runs strict preflight (normalization plus OpenShell policy compilation), and records exact document bytes, document SHA-256 and compiled-policy SHA-256 in a versioned candidate. Editing any field creates a new candidate and digest. The legacy direct-machine RoE remains accepted by the read-only compatibility endpoint, but cannot become a desktop candidate.

The next unit must expose a typed in-chat review card and a separate operator approval command. Approval must bind the displayed candidate ID and digest, save an operator receipt and exact bytes in protected SQLite before file publication, then create `plan/roe.json` with no-replace held-directory operations on Linux and Windows. A crash between the receipt and file must reconcile only matching bytes; an occupied or unsafe path must be visible as needs-attention. RoE approval must not write `.started`, start execution, or create an OpenShell sandbox. A model suggestion is untrusted input to `ScopeDraft` and can never call approval.

Go `start` now refuses a work whose protected state directory or workspace marker shows desktop ownership before it starts services or marks `.started`. The protected state check remains authoritative even if the workspace marker is later modified.
