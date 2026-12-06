# Public Quantum Harness 0.0.2 upgrade

The experimental Rust runtime now resolves `quantum-agent-harness =0.0.2` from
crates.io. `Cargo.lock` records its registry checksum. Direct API and SDK
dependencies stay on `0.0.1`. Harness 0.0.2 also depends on public Agent,
LLM, and SDK 0.0.1 crates, so their core types have one locked version.

## Compatibility boundary

Decepticon supplies its own `AgentOpts`, tools, backend, and ordered middleware.
Harness 0.0.2 names that constructor `agents::create_quantum_agent`. Its
`create_quantum_agent_preset` constructor is for the preassembled Harness
stack and would add tools and middleware outside Decepticon's role contract.
The 30 former `create_agent` references across production and test code use
the explicit constructor. The default Compose service still uses Python.

## Local verification

Commands ran in the shared build slot with the existing Cargo target:

- `cargo +1.100 check --manifest-path runtime/quantum-agent/Cargo.toml --locked -p decepticon-quantum-runtime`: passed; the public Harness 0.0.2 archive was downloaded from crates.io.
- `cargo +1.100 test --manifest-path runtime/quantum-agent/Cargo.toml --locked --lib`: 281 passed, 1 ignored, 0 failed.
- `cargo +1.100 clippy --manifest-path runtime/quantum-agent/Cargo.toml --locked --all-targets -- -D warnings`: passed.
- `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` and `git diff --check`: passed.

The public-dependency Docker release build remains to be run before this PR
is marked ready. The default Compose stack is still Python, so these checks
do not establish CLI/TUI or provider-backed runtime parity. GitHub Actions
are not assumed to run because the account has reported billing limits.

Source API: [Quantum Agent Harness v0.0.2](https://github.com/BitterSecurity/quantum-agent-harness/releases/tag/v0.0.2).
