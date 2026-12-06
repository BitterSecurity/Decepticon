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

After #1264 merged, branch `04ac10e7cc4df2ae921493140d8d4e0aaf7cca11`
merged the new `main` without rewriting history. The combined server passed
the locked package check, 289 library tests with one ignored and no failures,
and all-targets Clippy with `-D warnings`. An independent review found no
duplicate Quantum crate version or preset constructor call.

The public-dependency Docker release build passed in 15 minutes 58 seconds.
Image `sha256:7c9dbba90b51274554e02351ef96c1f6db26e4982c50adc1c234fd8e2b134d51`
has the exact branch revision label and runs as the non-root `decepticon` user.
With the `eco` role profile and a local LiteLLM proxy using a temporary copy
of an existing Codex OAuth credential, the image returned `/ok` HTTP 200 and
registered 21 assistants. `/runs/wait` returned HTTP 200 and an AI message
for `recon` in 1.78 seconds with response model `auth/gpt-6-luna`. The same
API returned HTTP 200 and an AI message for `decepticon` in 2.48 seconds
with response model `auth/gpt-6-astra`. No credential content was logged.

This smoke used in-memory checkpoints. The default Compose stack still runs
Python; CLI/TUI, persisted resume, OpenShell admission, and every provider
route remain outside this PR's measured scope. GitHub's Docker matrix skipped
on the code head, so the local image build supplies that evidence. The PR
records the final head's hosted check status before merge.

Source API: [Quantum Agent Harness v0.0.2](https://github.com/BitterSecurity/quantum-agent-harness/releases/tag/v0.0.2).
