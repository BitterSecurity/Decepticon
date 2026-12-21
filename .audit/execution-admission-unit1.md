# Execution admission unit 1 verification

## Scope

Base: `main@5c02284eb3074067c5ef06eb6028d3f5b72d7baa`

This unit adds WorkStore schema v6. It records one immutable `ExecutionIntent` and one mutable `SandboxReconciliation` seed in the same SQLite transaction, and creates the empty immutable `sandbox_bindings` receipt ledger required by the accepted architecture. It does not call OpenShell, expose an HTTP route, create a Quantum run, or edit `CHAGELOG.md`.

## Data shape

`execution_intents` binds one Work to the client request, the Work owner nonce, the exact RoE candidate and intake turn, the operator action, the RoE and compiled policy digests, and a product-owned validated OCI distribution reference pinned by a lowercase SHA-256 digest. The image is not caller transport data. Update and delete triggers keep the record immutable while the Work exists.

`sandbox_reconciliations` binds the intent to `pending`, `reconciling`, `admitted`, or `needs_attention`. The row has a compare-and-swap attempt token, a bounded optional reason code, and timestamps. Unit 1 only inserts `pending`.

`sandbox_bindings` records the immutable workspace/sandbox identity, runtime generation, effective-policy evidence, optional image evidence, binding digest, and admission time. Its triggers make a matching receipt the only transition to `admitted`; direct admission, receipt mutation, deletion, or demotion fails closed.

## Commit sequence

- `bd816507` adds the RED behavior and migration tests.
- `5d696244` adds schema v6 and the WorkStore implementation.
- `3a610d19` adds the correction RED for trusted clock/config, schema receipt, and held-handle verification.
- `a03d0fac` adds distinct RED coverage for no-op triggers, orphan rows, and FK-free lookalike schema.
- `a84377cf` implements the independent-review root fixes.
- `f371dc2f` completes edge-case and lint corrections.
- `425806c0` closes the final OCI grammar gap by permitting a numeric port only in the first registry component.
- `19f8c9c3` adds RED cases for exact Distribution path separators, the 255-byte remote-name boundary, registry ports, and bracketed IPv6.
- `fb9edd78` replaces the permissive whitelist with the official path, registry, IPv6, digest, and length grammar.

The RED command was:

```text
bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_execution_intent
```

It exited 101 before production edits. The first diagnostic reported unresolved imports for `ExecutionIntent`, `SandboxReconciliationState`, and `StartExecution`. The remaining diagnostics reported the missing intent methods. This was the expected behavior gap.

The correction RED command exited 101. Its first diagnostic was `E0432`, unresolved import `work_store::PinnedSandboxImage`; subsequent diagnostics proved that `StartExecution` still owned `sandbox_image` and the only claim method still exposed caller-supplied time.

The Distribution-grammar RED exact test exited 101 on `ghcr.io/team...bad/image@sha256:<digest>`, proving that the former component whitelist accepted separator sequences forbidden by the official grammar. The same RED commit covers triple underscores, mixed separators, a 256-byte remote path, and valid dot/underscore/dash-run/domain-port/IPv6 forms.

## Verification

The v5 base test proved that the old store rejects `user_version=6` without rewriting it:

```text
bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_store future_schema_is_rejected_without_rewriting_version -- --exact
1 passed; 0 failed
```

The final focused regression command was:

```text
bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_execution_intent --test work_store --test work_roe
work_execution_intent: 14 passed; 0 failed
work_store: 21 passed; 0 failed
work_roe: 7 passed; 0 failed
```

The final candidate package gate at `09f6ce26` passed with 489 library tests, 16 intentional environment-dependent ignores, and every binary, integration, and documentation test green:

```text
bash scripts/dev-rust.sh test -p decepticon-quantum-runtime
exit 0
```

The private production-path clock tests passed:

```text
bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --lib work_store::execution_intent::tests
4 passed; 0 failed
```

The replay correction had no production RED. The implementation already returned an exact stored intent before live-window validation. The gap was the test claim. `exact_replay_after_expiry_returns_stored_intent` creates inside a controlled window. It then supplies a clock sample after the exclusive end, changes the configured product image, and asserts that the stored intent is unchanged.

The same exact test passed 1/1 on native Windows with Rust 1.100.1, Visual Studio 2022 Build Tools, the retained shared target, one build job, incremental compilation disabled, offline dependencies, and test debug information disabled. C: had 5,514,838,016 bytes free after the run. The build emitted one pre-existing test-only dead-code warning for `references::fetch::Git::at`; it did not affect the result and this unit did not change that code.

The compile and lint commands were:

```text
bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime
exit 0

bash scripts/dev-rust.sh clippy -p decepticon-quantum-runtime --all-targets -- -D warnings
exit 0
```

The first Linux-to-MSVC cross-check did not load the installed Visual Studio environment, so `ring` and `aws-lc-sys` stopped before compiling Decepticon. A native Windows rerun on head `bde4eb0a` corrected that test harness by loading Visual Studio 2022 Build Tools with `VsDevCmd`, proving the exact `Hostx64\\x64\\lib.exe`, and selecting installed Cargo 1.100.1. It reused `C:\\Users\\catow\\AppData\\Local\\decepticon-quantum-target` through the shared build slot with one job, incremental compilation disabled, offline dependencies, and test debug information disabled. The clean exact-source run compiled in 4 minutes 16 seconds and passed:

```text
work_execution_intent: 13 passed; 0 failed
work_roe: 6 passed; 0 failed
work_store: 18 passed; 0 failed
```

The Linux-only RoE mode/symlink cases account for the platform test-count difference. C: had 5,412,274,176 bytes free after the verified run. The retained shared target is the latest verified native artifact; no cache or source was removed.

After the Distribution parser correction, native Windows was rerun on exact code head `99376846` with the same controlled environment. The retained dependencies reduced compilation to 1 minute 11 seconds; `work_execution_intent` passed 13/13, `work_roe` passed 6/6, and `work_store` passed 18/18. C: had 5,446,176,768 bytes free after this final verified run.

`--focused clippy` is not a supported build-slot mode and exited 2 with `--focused requires a limited debug build.` The non-focused command above acquired the shared slot and passed.

The migration test captures every pre-v6 WorkStore table row with text and blobs encoded as hex. It resets that database to `user_version=5`, opens it with schema v6, and compares every captured row. It confirms that all three v6 tables are empty after upgrade. Tests cover atomic seed creation, concurrent competing requests, exact replay after expiry and product image change, stale displayed approval data, changed replay data, trusted UTC resampling at the final commit boundary, blackout and malformed intervals, held-handle RoE symlink/mode rejection, binding-only admission, immutable ledgers, exact trigger/FK contracts, FK-free lookalikes, and orphan rows.

## Deferred work

The next units own the local HTTP contract, complete inventory classification, external reconciliation, binding population, and guarded health operation. Unit 1 does not claim those paths work.

Entire remains enabled for the branch. `entire status` reports `Codex project layer missing in this worktree · run 'entire doctor'`; no hook or trust setting was bypassed or modified.
