# Desktop work sandbox identity verification, 2026-12-16

Source head: this task branch. The unit adds protected WorkStore identity, complete OpenShell inventory inspection, and an internal provisioning method for one stable sandbox name. The method has no chat/CLI/Tauri caller, run grant, admission reader or tool transport, so no execution is available.

- `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all`: passed.
- `git diff --check`: passed.
- The existing approved-work lifecycle test now checks stable WorkId-derived OpenShell names and protected owner nonce after approval. It has not run at this head.
- Workspace and sandbox creation observe the full inventory after an uncertain timeout, reject duplicate/foreign resources, and recheck approval and time before and after asynchronous steps, including after the final image and inventory reads. The image must use a SHA-256 digest and is compared with the observed sandbox spec. A focused pure test covers zero, one, duplicate, foreign-owner and wrong-name inventory entries; this test has not run at this head. Timeout, reconnect, and gateway behavior still need fake and live gateway tests.
- Rust tests and native desktop/OpenShell QA are pending because Windows C: free space was 3.9 GiB, below the shared build-slot 5 GiB floor. No test pass is claimed.

The next unit must add an explicit run grant and per-operation admission reader before wiring any caller. Fake and real gateway tests must prove the single-sandbox and isolation claims. Native packaging and product flow remain unverified.
