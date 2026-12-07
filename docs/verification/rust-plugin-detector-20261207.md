# Rust plugin specialist tool contracts — 2026-12-07

## Scope

The Python `detector` plugin factory selects `cve_lookup` followed by
`cve_by_package`, without Bash or sandbox notification middleware. `patcher`
selects the four admitted Bash tools only. `exploiter` selects
`cve_poc_lookup`, `cve_lookup`, `cve_by_package` and `payload_search`, then
the four admitted Bash tools. All three have a 2,000-step budget. The Rust
role selector supplies these tools to `SpecialistEnvironment::build_with_mode`
in the same order. The server still registers only the standard graph family.
This change does not activate the six plugin graphs or CLI `/plugins`.

## Verification

On the first focused run, `cargo +1.100 test --locked --manifest-path
runtime/quantum-agent/Cargo.toml --lib
roles::tests::detector_uses_only_its_python_intelligence_tools -- --exact`
compiled dependencies and reached the runtime crate, then failed with E0716
because the new test borrowed a tool name from a temporary vector. The test
now retains that vector before collecting names. The corrected source passed
all seven `roles::tests` in the shared build slot.

After the `patcher` and `exploiter` additions, `cargo +1.100 test --locked
--manifest-path runtime/quantum-agent/Cargo.toml -p
decepticon-quantum-runtime --lib --quiet` passed on the same source: 353
passed, 0 failed, 6 ignored. `cargo +1.100 check --locked --manifest-path
runtime/quantum-agent/Cargo.toml -p decepticon-quantum-runtime --bin server`
passed. Library and server `cargo +1.100 clippy --locked --manifest-path
runtime/quantum-agent/Cargo.toml -p decepticon-quantum-runtime --lib --bin
server -- -D warnings` passed. Each Cargo command used the shared build slot.
Rustfmt and `git diff --check` passed. C: free space was 11,012,460,544 bytes
after these checks. The server binary has been checked but not run with this
unregistered plugin role. Real model, OpenShell and CLI/TUI plugin flows remain
unverified.

## Remaining parity work

The `scanner` and `verifier` plugin contracts, the `vulnresearch`
orchestrator, startup bundle selection and runtime bundle toggles remain open
in issue #1261 and #1267.
Real model, admitted OpenShell and CLI/TUI plugin flows have not been tested
by this unregistered role contract.
