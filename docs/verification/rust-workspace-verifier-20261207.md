# Rust workspace verifier: local evidence

The #1263 focused Rust test run used `cargo +1.100 test --locked --lib verification::tests` from `runtime/quantum-agent` on 2026-12-07. It completed 11 tests successfully; the live OpenShell test was ignored as designed. `cargo +1.100 fmt --all -- --check` and `git diff --check` passed. This is compile and unit evidence, not a live sandbox result.

After merging `main` at `a7c18310caa5347fd0df6d7e66bf1fe64dd6fb4b`, the server check passed. Harness 0.0.2 renamed the test helper to `create_quantum_agent`; the first library test compilation exposed the old name, which was corrected. The rerun passed 11 focused tests with the live test ignored; the full library run passed 300 tests with 2 ignored. Library Clippy with `-D warnings`, format, and diff checks passed. An isolated OpenShell gateway returned a healthy HTTP 200 response with version 0.1.11 on its local health endpoint. No sandbox has been admitted in this run yet.

To run the opt-in test against a local gateway, make the Decepticon sandbox image available to that gateway and run:

```sh
cd runtime/quantum-agent
DECEPTICON_OPENSHELL_ENDPOINT=http://127.0.0.1:8080 \
DECEPTICON_OPENSHELL_IMAGE=ghcr.io/bittersecurity/decepticon-sandbox:latest \
cargo +1.100 test --locked --lib live_openshell_workspace_verifier -- --ignored
```

The test creates a unique temporary host workspace with `192.0.2.1/32` as its approved RoE scope and no OSINT hosts. It makes no target network probe. It uses a real `LocalBindingResolver` admission, runs `printf EXPLOITED` and the mandatory `printf DENIED` control in the managed sandbox, checks complete CVSS and distinct signals, and requires the verifier's `/kill_session` cleanup to succeed. It then deletes only the fixture's derived sandbox name through the OpenShell SDK and waits for deletion, including when provisioning or verification fails.

The temporary host workspace cannot be `/workspace` on this WSL host. This test therefore calls the private verifier with its admitted daemon binding; it does not exercise the full `admitted_tool` host `/workspace` path mapping. That path still needs a container run with a mounted `/workspace` fixture before #1263 is considered end-to-end verified.
