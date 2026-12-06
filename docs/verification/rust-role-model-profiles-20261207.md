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
- Focused tests and package check results are recorded in the PR. A provider
  credential-backed model response has not been measured here.
- A role profile requires `DECEPTICON_QUANTUM_MODEL_ROUTE_MODE=litellm` and an
  operator-managed LiteLLM proxy endpoint with registered aliases and
  credentials. The Rust server does not configure LiteLLM routes or translate
  provider OAuth into direct calls. A single explicit model can use any
  compatible configured endpoint.
- The default Compose stack still runs Python; this branch does not migrate
  existing checkpoints or cut over the CLI/TUI.

## Production-path source audit

The production server constructs role models through `ChatOpenAi::new` and
explicit per-run models through `instantiate_openai`. `GenericFakeChatModel`
references in this runtime are confined to test-only modules (`#[cfg(test)]`
or `tests.rs` loaded through `#[cfg(test)]`).
