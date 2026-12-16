# Work-owned pending artifact revisions, 2026-12-16

This unit adds a trusted `WorkStore` preparation API. A full `Artifact` supplies identity, canonical path, draft and rendered Markdown. The service recomputes these values, checks revision order and previous hash in the insertion transaction, and requires the exact claimed work, intent and generation. It keeps an immutable, size-bounded copy of the label, number, kind and revision with a hash. Empty revision reasons and identity changes conflict with the contract. Equal retries are idempotent; changed bytes conflict. A trusted retry read checks the stored hash, revalidates the path and rendered Markdown, and requires the same work and source claim.

Pending copies are not workspace files or visible findings. There is no publication, committed result read, notice, agent tool or desktop connection in this unit. The later publication unit must provide safe held-handle path operations and separate immutable revision and current projection paths before any result becomes visible.

Local verification:

- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all`: passed.
- `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime`: deferred before compilation (exit 75) on the latest retry. Windows C: had 0.6 GiB free (5 GiB required); WSL had 748.1 GiB free (20 GiB required). No Cargo pass is claimed.
- Focused Rust test `pending_copy_requires_exact_claim_and_equal_retry` now covers valid stale-claim input, identity drift, empty reason, and saved-byte revalidation; it could not run while the coordinator rejected compilation.
