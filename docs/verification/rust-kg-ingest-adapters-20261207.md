# Rust KG scanner-output parser verification

## Scope

This unit parses artifact bytes for `nmap_xml`, `nuclei_jsonl`, `httpx_jsonl`, and `sarif` into Python-compatible observation JSON plus the adapter's pre-write summary. It is exported from the Quantum runtime research module. No production role or tool registers it. Scanner execution, filesystem access, engagement authorization, and atomic Neo4j recording remain caller responsibilities.

The Rust observations use the same `kind`, deterministic `key`, `label`, `props`, and `edges_out` shape consumed by `kg_record`. Nmap AI port/banner evidence and httpx path/title/header evidence preserve Technology categories and `guess` for corroborating-only signals. The XML parser refuses document type declarations, so external entities cannot be resolved.

## Local verification

On the isolated task branch from `origin/main` `5ed3cffe04f178171ec4353907ff3b649ff5bf1c`, with Rust 1.100, `CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, and a task-owned target:

- Focused `cargo test --locked --lib research::kg_ingest::tests`: 7 passed.
- Full `cargo test --locked --lib`: 324 passed, 6 ignored.
- `cargo check --locked --lib`: passed.
- `cargo clippy --locked --lib -- -D warnings`: passed.
- `cargo fmt --all -- --check` and `git diff --check`: passed.

The tests use representative inputs from the Python KG ingest unit fixtures and assert counts, keys, edges, severity, falsey fallback values, and AI evidence semantics. They also check DTD rejection, malformed tags and attributes. All Cargo gates used the shared build coordinator. No live Neo4j or active scanner run was performed because this unit has no I/O or writer integration.

## Limits

The parser returns its summary before graph write; a future tool must append `records` from the actual writer. It does not replace the Python plugin registry, `api_spec` adapter, live Neo4j integration, or the active service. Malformed JSONL lines are counted as skipped; malformed top-level SARIF and malformed XML return errors. No OSS version or release artifact changes.
