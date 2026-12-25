# Tool-free Decepticon intake graph verification

`decepticon_intake` is a separate Quantum graph with the Decepticon model
assignment and an interview prompt. It uses no tools, middleware or
subagents. The existing execution and Soundwave builders remain separate.

## Local checks on 2026-12-17

| Check | Result |
| --- | --- |
| Linux focused Rust `--lib intake` through `scripts/dev-rust.sh` and the shared build slot | 2 passed. The invoked graph had no `tools` node, the model request carried no tool definitions, and the purpose API returned `intake` while Soundwave remained `planning`. |
| Linux focused `--bin server` check and library/server Clippy with `-D warnings` through the shared slot | Passed. The registered server binary compiled. |
| Native Windows Cargo 1.100 `test --locked --lib intake` through the shared slot | 2 passed in a Windows `.exe` test artifact; compile 1m 41s, test 0.01s. An unrelated `Git::at` test helper produced one dead-code warning. |
| Rustfmt and `git diff --check` | Passed. |

The native target was
`C:\Users\<user>\AppData\Local\decepticon-quantum-target`. The retained test
artifact was
`C:\Users\<user>\AppData\Local\decepticon-quantum-target\debug\build\decepticon-quantum-runtime\6e1b33b45b8ebede\out\decepticon_quantum_runtime-6e1b33b45b8ebede.exe`.

An additional native Windows server-binary check was deferred by the shared
build slot before compilation with exit 75: C: had 4.8 GiB free against the
5 GiB admission floor; WSL had 756.1 GiB free. The measured headroom and
retry note are in the local storage-maintenance record. This does not revoke
the native library test or Linux server check results.

This unit proves the compiled intake graph's tool boundary against a mock
model. It does not prove a real provider answer, WorkStore or thread binding,
operator RoE approval, OpenShell isolation, CLI flow or desktop behavior.
