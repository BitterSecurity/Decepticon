# Execution admission unit 1 verification

## Scope

Base: `main@5c02284eb3074067c5ef06eb6028d3f5b72d7baa`

This unit adds WorkStore schema v6. It records one immutable `ExecutionIntent` and one mutable `SandboxReconciliation` seed in the same SQLite transaction. It does not call OpenShell, expose an HTTP route, create a Quantum run, or edit `CHAGELOG.md`.

## Data shape

`execution_intents` binds one Work to the client request, the Work owner nonce, the exact RoE candidate and intake turn, the operator action, the RoE and compiled policy digests, and a pinned sandbox image. Update and delete triggers keep the record immutable while the Work exists.

`sandbox_reconciliations` binds the intent to `pending`, `reconciling`, `admitted`, or `needs_attention`. The row has a compare-and-swap attempt token, a bounded optional reason code, and timestamps. Unit 1 only inserts `pending`.

## Commit sequence

- `bd816507` adds the RED behavior and migration tests.
- `5d696244` adds schema v6 and the WorkStore implementation.

The RED command was:

```text
bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_execution_intent
```

It exited 101 before production edits. The first diagnostic reported unresolved imports for `ExecutionIntent`, `SandboxReconciliationState`, and `StartExecution`. The remaining diagnostics reported the missing intent methods. This was the expected behavior gap.

## Verification

The v5 base test proved that the old store rejects `user_version=6` without rewriting it:

```text
bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_store future_schema_is_rejected_without_rewriting_version -- --exact
1 passed; 0 failed
```

The final focused regression command was:

```text
bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_execution_intent --test work_store --test work_roe
work_execution_intent: 7 passed; 0 failed
work_store: 21 passed; 0 failed
work_roe: 7 passed; 0 failed
```

The compile and lint commands were:

```text
bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime
exit 0

bash scripts/dev-rust.sh clippy -p decepticon-quantum-runtime --all-targets -- -D warnings
exit 0
```

`--focused clippy` is not a supported build-slot mode and exited 2 with `--focused requires a limited debug build.` The non-focused command above acquired the shared slot and passed.

The migration test captures every pre-v6 WorkStore table row with text and blobs encoded as hex. It resets that database to `user_version=5`, opens it with schema v6, and compares every captured row. It also confirms that both new tables are empty after upgrade. The intent tests cover atomic seed creation, concurrent competing requests, exact replay after the window expires, stale displayed approval data, changed replay data, published RoE tampering, mutable reconciliation, immutable intent triggers, and verifier rejection when a trigger is missing.

## Deferred work

The next units own the local HTTP contract, OpenShell capability probes, complete inventory classification, external reconciliation, immutable binding, and guarded health operation. Unit 1 does not claim those paths work.
