# Local Quantum protocol capability verification

Issue #1483: the operator API advertises the additive `roe-preflight`
capability, while the Rust local CLI decoded capabilities as a closed enum.
The real server protocol test failed before any CLI command could use the
response.

## Reproduction and results on 2026-12-17

| Check | Result |
| --- | --- |
| Current `main` Rust all-target tests before the fix | Failed at `tests::reads_real_quantum_protocol_and_bundles` with `invalid local Quantum protocol response`. The single test reproduced the same failure. |
| Linux `bash scripts/dev-rust.sh test --locked --all-targets` after the fix | 20 test suites, 510 passed, 19 intentionally ignored, none failed. The real server/client test passed. |
| Linux all-target Clippy with `-D warnings` through the shared build slot | Passed. |
| Native Windows Cargo 1.100 `test --locked --bin quantum_local` through the shared build slot | 8 passed, including the real server/client test, unsupported schema and missing bundle capability cases. Compile 52.55s; test 0.02s. |
| `cargo fmt --all -- --check` and `git diff --check` | Passed. |

The native target was
`C:\Users\<user>\AppData\Local\decepticon-quantum-target`. The retained
Windows test artifact was
`C:\Users\<user>\AppData\Local\decepticon-quantum-target\debug\build\decepticon-quantum-runtime\1a24b6011670ae06\out\quantum_local-1a24b6011670ae06.exe`.

The client still requires protocol schema version 1, runtime `quantum-rust`,
and an exact `bundle-inventory` advertisement before requesting inventory.
This fix permits other additive capability names within that schema. It does
not change RoE admission, agent execution or sandbox authority.
