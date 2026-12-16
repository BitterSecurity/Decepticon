# Desktop work sandbox identity verification, 2026-12-16

Source head: this task branch. The unit adds protected WorkStore identity and read-only OpenShell inventory inspection. It does not create a workspace or sandbox, admit a run, or issue a tool capability.

- `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all`: passed.
- `git diff --check`: passed.
- The existing approved-work lifecycle test now checks stable WorkId-derived OpenShell names and protected owner nonce after approval. It has not run at this head.
- Rust tests and native desktop/OpenShell QA are pending because Windows C: free space was 3.9 GiB, below the shared build-slot 5 GiB floor. No test pass is claimed.

The next unit must add an explicit run grant, then perform bounded workspace creation, complete inventory reconciliation, pinned image and live policy checks, and a per-operation admission reader. A real gateway test must prove the single-sandbox and isolation claims.
