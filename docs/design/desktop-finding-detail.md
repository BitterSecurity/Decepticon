# Saved Finding detail

Each completed desktop run records a Finding event with an immutable revision number. The renderer requests a detail by work ID and event sequence. WorkStore verifies that the event belongs to an ended run for that work, resolves its document UUID and revision, then validates the protected revision bytes, stored hashes and rendered content. It returns a typed Finding detail without exposing a sandbox or host path.

The Findings card opens the saved Markdown as plain text inside the current work. A work switch removes the old detail component and discards its pending response. Legacy Finding events lack revision identity and remain summary-only. The development browser preview uses synthetic content labeled as a preview; no target or sandbox is accessed.

The read does not infer a later revision or promote an unverified Evidence event. An evidence detail requires its own provenance model and host record.
