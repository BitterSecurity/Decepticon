# Rust detector tool contract — 2026-12-07

## Scope

The Python `detector` plugin factory selects `cve_lookup` followed by
`cve_by_package`, uses no Bash tool or sandbox notification middleware, and
sets a 2,000-step budget. The Rust role selector now supplies the same two
existing Quantum tools to `SpecialistEnvironment::build_with_mode`. The
server still registers only the standard graph family. This change does not
activate the six plugin graphs or the CLI `/plugins` command.

## Verification

On the first focused run, `cargo +1.100 test --locked --manifest-path
runtime/quantum-agent/Cargo.toml --lib
roles::tests::detector_uses_only_its_python_intelligence_tools -- --exact`
compiled dependencies and reached the runtime crate, then failed with E0716
because the new test borrowed a tool name from a temporary vector. The test
now retains that vector before collecting names. This correction has not been
compiled or run yet.

`cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all --
--check` and `git diff --check` passed after the correction. C: free space
fell to 10,567,163,904 bytes (9.84 GiB). The shared build coordinator's
10 GiB admission prevents another Cargo check, test or Clippy run. No server
binary, real model, OpenShell or CLI/TUI parity claim is made from this
failed focused run.

## Remaining parity work

The other five plugin roles, the `vulnresearch` orchestrator, startup bundle
selection and runtime bundle toggles remain open in issue #1261 and #1267.
Real model, admitted OpenShell and CLI/TUI plugin flows have not been tested
by this unregistered role contract.
