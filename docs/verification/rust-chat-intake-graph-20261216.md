# Decepticon intake graph local verification

The `decepticon_intake` Quantum graph uses the Decepticon model assignment. It has its own prompt and purpose. The graph builder passes no tools, middleware, or structured output strategy to Quantum Harness. The existing `decepticon` execution graph and Soundwave graph keep their current builders.

On 2026-12-16, the following checks ran in `/home/catow/GIT/decepticon-chat-intake-graph`:

| Check | Result |
| --- | --- |
| `bash scripts/dev-rust.sh --focused test -p decepticon-quantum-runtime --lib intake` | 2 passed. The compiled graph had no `tools` node, and the mock model received no tool definitions. The purpose handler returned `intake` for `decepticon_intake` and kept Soundwave as `planning`. |
| `bash scripts/dev-rust.sh --focused check -p decepticon-quantum-runtime --bin server` | Exit 0. The server binary compiled with intake graph registration. |
| `bash scripts/dev-rust.sh --focused clippy -p decepticon-quantum-runtime --lib --bin server -- -D warnings` | Exit 0. |
| `npm --workspace @decepticon/cli test -- src/hooks/useAgent.test.tsx src/commands/rolePurpose.test.ts` | 87 passed. Switching from Soundwave to intake created a distinct thread. The intake request had no execution or planning configuration, model override, or run controls, and did not call Red approval preflight. The client accepted `intake` and rejected unknown and unavailable purposes. |
| `bash /home/catow/.local/bin/with-build-slot npm --workspace @decepticon/streaming run build` then `npm --workspace @decepticon/cli run typecheck` | Both exited 0. The first typecheck attempt could not resolve the unbuilt local `@decepticon/streaming` package; building that workspace package resolved it. |
| `bash scripts/dev-rust.sh --focused fmt --all -- --check` and `git diff --check` | Exit 0. |

These checks prove the compiled intake graph's tool boundary and its role purpose contract with a mock model. They do not prove a real model answer, WorkStore persistence, thread purpose pinning, proposal approval, OpenShell isolation, or desktop behavior. The graph cannot approve RoE or start execution. A later service unit must bind its thread to one work and persist a structured proposal through a trusted operator path.

Independent review found that current intake threads failed `validateThread` after restart and that `/mode` and the footer called intake RED. Three new regression assertions failed at the reviewed head: the saved intake thread was rejected as an unsupported assistant, `/mode` reported `Current mode: red`, and the footer displayed `Mode RED`. After the correction, `npm --workspace @decepticon/cli test -- src/utils/threadStore.test.ts src/commands/mode.test.ts src/components/SessionFooter.test.tsx src/hooks/useAgent.test.tsx` passed 98/98 tests. The real HTTP thread-store fixture saved and reopened the current intake thread after a module restart while refusing legacy intake adoption. The hook resumed that thread without Red approval or execution configuration. `/mode intake` and the footer displayed the distinct intake state. The full CLI test suite passed 330/330 across 42 files; CLI typecheck exited 0.

An optional CLI production build attempt through the shared build coordinator returned 75 before starting: Windows C: had 4.7 GiB free against the coordinator's 5 GiB minimum, while WSL had 755.0 GiB free. The affected tests and typecheck above ran; this record does not claim a new production CLI artifact from that attempt.

A second review found that the CLI could select Intake on a server without its graph. Three new hook regressions failed at the reviewed head: switching from an existing planning thread incorrectly succeeded, an environment-selected Intake prompt created a thread, and restoring a saved Intake thread replaced the current session. The correction checks the existing `/assistants/search` graph registration before each transition. A fourth case verifies that startup restoration refuses a saved Intake thread before loading its checkpoint. The focused hook suite passed 86/86, the full CLI suite passed 334/334 across 42 files, `npm --workspace @decepticon/cli run typecheck` exited 0, and `git diff --check` exited 0. The tests use a mock graph catalog; a real Python or Rust server compatibility run remains unmeasured in this unit.
