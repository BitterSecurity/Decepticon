# Rust role model profiles: local verification

This proposed change ports the Python `AGENT_TIERS`, `AGENT_TEMPERATURES`,
`METHOD_MODELS`, credential priority, profile, and role override selection into
the Rust Quantum runtime. The Python source remains the fixture oracle; Rust
does not execute Python at runtime.

## Design decision

| Shape | State owner | Cost |
| --- | --- | --- |
| Static Rust match tables | Rust source | Repeats large provider and role lists in branches; hard to audit against Python. |
| Bundled JSON catalog | `role_model_catalog.json` | One data source for 46 methods and 27 roles; Rust owns validation and dynamic endpoint rules. |

The bundled JSON catalog was selected. `RoleModelAssignment` is the typed
boundary for each role: primary alias, ordered fallbacks, and temperature.
`role_models.rs` owns credential detection and alias resolution. The server
instantiates a real `ChatOpenAi` per role, then gives the same role assignment
to fallback middleware. The model override middleware retains the per-run
selection path; the fallback middleware suppresses profile fallbacks when a
different per-run model is explicitly selected.

The Python factory applies its generic 24-character API-key heuristic to
`AWS_ACCESS_KEY_ID` and `GOOGLE_APPLICATION_CREDENTIALS`. That excludes normal
20-character AWS access IDs and treats a path as a key. Rust detects Bedrock
from an access ID plus secret and Vertex from a readable, nonempty JSON file.
This is an intentional correction, covered by focused tests. The LiteLLM
proxy still supplies the AWS region and checks whether either credential
actually authenticates; file presence alone does not prove a valid Vertex
service account.

## Local results

- Rust fixtures recorded from `LLMModelMapping.from_credentials_and_profile`
  cover `eco`, `max`, and `test` profiles with coordinator, detector and recon
  assignments. They include method priority and tiers with missing model slots.
- Focused tests and package check results are recorded in the PR. On
  2026-12-07 KST, the local LiteLLM proxy routed `auth/gpt-6.1-sol` through
  an existing Codex OAuth credential. The ignored Rust test returned a
  nonempty assistant response in both profile-selected `detector`/`eco` mode
  (1/1 passed, 2.04 seconds) and explicit single-model mode (1/1 passed,
  1.64 seconds). Both used `ChatOpenAi`, a key file, and the same local
  `http://127.0.0.1:4009/v1` endpoint. No token or key was printed. This is
  direct client evidence; the latest Rust server API and CLI/TUI were not
  exercised by these two calls.
- The first release image built from PR head `c1c8f869` exited during server
  startup with `graph autohunt: ValueError('Autohunt requires the Soundwave
  planning role')`. The role profile selection passed `autohunt` as the
  internal planning-agent role, while `build_autohunt_agent` requires the
  Soundwave planning role. The Python autohunt factory also chooses the
  Soundwave model, fallbacks, and middleware role. The correction maps the
  autohunt graph to the Soundwave role for those paths and retains its own
  prompt and graph identifier. The corrected image and server API measurements
  follow.
- A release image built from code head `0bdc20851ef047777204b8f9c25a6ba30a7da745`
  passed `cargo build --locked --release` in 16 minutes 26 seconds. The local
  image ID is `sha256:b0928f7807e9cfc9a5bd0e24d54f8370970a866d1e6757ceebd4512d3bf6d9c6`;
  its OCI revision label matches that code head and it runs as the non-root
  `decepticon` user. With `eco`, `openai_oauth`, and the local LiteLLM endpoint,
  the server returned `/ok` HTTP 200 and registered 21 assistants. A direct
  `detector` request returned 422 because it is an internal specialist rather
  than a registered top-level assistant; the smoke then used `recon`.
- The new image's `/runs/wait` returned HTTP 200 with a nonempty assistant
  message for `recon` in 1.88 seconds and `decepticon` in 2.34 seconds. The
  response metadata reported `auth/gpt-6-luna` and `auth/gpt-6-astra`,
  respectively; the LiteLLM proxy logged successful chat-completion requests.
  A second container set `DECEPTICON_MODEL_SOUNDWAVE=auth/gpt-6.1-sol` and
  `DECEPTICON_MODEL_AUTOHUNT=auth/gpt-6-luna`. Its `autohunt` run returned HTTP
  200 in 2.22 seconds with response model `auth/gpt-6.1-sol`, confirming that
  the graph uses the Soundwave override as the Python factory does. These
  smoke runs used an existing Codex OAuth credential copied into temporary
  local storage; no credential content was logged.
- An ignored Rust integration test in `runtime/quantum-agent/tests/live_model.rs`
  sends a real `ChatOpenAi` request and requires a nonempty assistant response.
  An explicit model can use any working OpenAI-compatible endpoint and a local
  key file:

  ```sh
  DECEPTICON_LIVE_MODEL_BASE_URL=http://127.0.0.1:4000/v1 \
  DECEPTICON_LIVE_MODEL_MODEL=your-model-id \
  DECEPTICON_LIVE_MODEL_KEY_FILE=/path/to/proxy-key-file \
  cargo +1.100 test --manifest-path runtime/quantum-agent/Cargo.toml \
    --locked --test live_model -- --ignored --nocapture
  ```

  Cargo checks and Docker builds used the maintainer's shared build
  coordinator; HTTP smoke requests ran against the built image outside it.

  Omit `DECEPTICON_LIVE_MODEL_MODEL` to exercise selection from the configured
  role profile and credential inventory. This mode requires a LiteLLM proxy
  with the selected alias registered. For example, an operator with a valid
  Codex credential file can set `DECEPTICON_AUTH_CHATGPT=true`,
  `CODEX_AUTH_PATH=/path/to/auth.json`, and
  `DECEPTICON_QUANTUM_MODEL_ROUTE_MODE=litellm` before running the same command.
  `DECEPTICON_LIVE_MODEL_ROLE` optionally selects another catalog role.
  The test ignores desktop/forced model environment values to keep these two
  modes explicit. A missing endpoint, key file, or profile route fails clearly.
  Compilation or an ignored result does not establish provider access. This
  direct client request by itself does not verify the Rust server API or
  CLI/TUI flow.
- A role profile requires `DECEPTICON_QUANTUM_MODEL_ROUTE_MODE=litellm` and an
  operator-managed LiteLLM proxy endpoint with registered aliases and
  credentials. The Rust server does not configure LiteLLM routes or translate
  provider OAuth into direct calls. A single explicit model can use any
  compatible configured endpoint.
- The default Compose stack still runs Python; this branch does not migrate
  existing checkpoints or cut over the CLI/TUI. The image smoke used in-memory
  persistence and did not measure streaming, interrupts, OpenShell admission,
  every provider route, or existing client flows.

## Production-path source audit

The production server constructs role models through `ChatOpenAi::new` and
explicit per-run models through `instantiate_openai`. `GenericFakeChatModel`
references in this runtime are confined to test-only modules (`#[cfg(test)]`
or `tests.rs` loaded through `#[cfg(test)]`).
