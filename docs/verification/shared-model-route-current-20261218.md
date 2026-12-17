# Shared Quantum model route

Base: remote `main` `414c4899316d889b2912ef5c7f314b80f137afa6`.

The API now resolves one typed route before graph setup. Direct mode requires an explicit model and does not query proxy inventory. LiteLLM mode validates assignments against the authenticated `/v1/models` response; healthcheck skips that network request. The resolver is exported for the native Work service to use in the next Intake integration. URL validation rejects credentials, query strings, fragments, and remote HTTP before reading the key file. The bundled private Compose `http://litellm:4000/v1` route remains valid only in LiteLLM mode; numeric loopback HTTP serves local models.

## Local verification

- `cargo fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check`: passed.
- `cargo metadata --manifest-path runtime/quantum-agent/Cargo.toml --locked --offline --no-deps --format-version 1`: passed.
- `git diff --check`: passed.
- `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --test work_model_route`: exit 75 before compilation. C: 1.4 GiB free versus the shared 5 GiB floor; WSL 758.7 GiB free versus 20 GiB.

No Rust compilation, API startup, or live provider result is claimed locally. Exact-head hosted Rust, Docker, and route tests are required before merge.

The first hosted Rust run compiled the library and server but failed to compile the new test fixture with E0716: the Rust 2024 return-position `impl Trait` conservatively captured the temporary input slice lifetime. The fixture closure owns a cloned map, so its return type now declares `+ use<>`. A small `rustc +1.100 --edition 2024 --emit=metadata` probe confirmed that shape compiles. The same run also reported an unused old server helper, which was removed. The updated PR head needs a new full gate.
