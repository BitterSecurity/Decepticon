# Contributing

First contribution? [Check the vouch requirements](../CONTRIBUTING.md#first-time-contributors)
before starting work. Write your request in your own words and wait for
maintainer approval. PRs from unvouched contributors close automatically,
including drafts.

For agents, skills, business workflows and client adapters, start with the
[current extension contract](design/extension-contract.md).

For version selection, local product gates, publication, update channels and
recovery, follow the [OSS release policy](../RELEASE.md). The daily workflow
prepares a correction and missing-entry batch for one protected sync PR; it
never pushes directly to `main`.

Contributions are welcome — whether you're a security researcher, AI engineer, or someone who cares about making defense better through offense.

---

## Development Setup

**Prerequisites**: Docker, Docker Compose v2, and [uv](https://docs.astral.sh/uv/) (for Python tooling locally).

```bash
git clone https://github.com/BitterSecurity/Decepticon.git
cd Decepticon

# Copy and configure environment
cp .env.example .env
# Edit .env — set at least one provider key, or set OLLAMA_API_BASE + OLLAMA_MODEL for local Ollama

# Start services with hot-reload (daily dev loop)
make dev

# Or run the full OSS UX (launcher → onboard → CLI) on local code
make dogfood
```

`make dev` uses `docker compose watch` — source changes sync into containers automatically without rebuilding. `make dogfood` is the release-shape verification path; see [makefile-reference.md](makefile-reference.md) for the full target list.

---

## Project Structure

```
runtime/quantum-agent/   # Quantum Agent server, work_server, and MCP binary

packages/decepticon/decepticon/  # Python package kept for the published path and library use
├── agents/          # Agent factory functions (create_*_agent)
├── core/            # Legacy compatibility paths; canonical shared types/utils are in core package
├── llm/             # Model profiles, LiteLLM configuration
├── middleware/       # Skill retrieval, filesystem, OPPLAN, RoE, fallback, etc.
└── tools/           # Bash, research (KG, CVE, chain planning), reporting

packages/decepticon/decepticon/skills/  # Reusable capability knowledge

clients/
├── launcher/        # Installed Go launcher
├── cli/             # TypeScript/Ink terminal UI
├── desktop/         # Tauri work shell; not in the OSS installer
└── shared/          # Shared streaming utilities (@decepticon/streaming)

config/              # LiteLLM proxy config (litellm.yaml)
containers/          # Dockerfile per service. Source Compose builds
                     # containers/quantum-agent.Dockerfile for the langgraph service.
```

---

## Quality Gates

Before opening a PR, run the quality checks:

```bash
make quality         # Full gate: Python + CLI + telemetry (run before opening a PR)

make lint            # Python only: ruff check + ruff format --check + basedpyright
make lint-fix        # Auto-fix Python lint and formatting
make quality-cli     # CLI: typecheck + build + vitest

make test            # Python tests in Docker
make test-local      # Python tests locally (requires uv sync --dev)
```

Minimum Python version: **3.13**

---

## Adding an Agent

1. Create the agent module. Pick a bundle:
   - `packages/decepticon/decepticon/agents/standard/{name}.py` for OSS-blessed agents shipped by default
   - `packages/decepticon/decepticon/agents/plugins/{name}.py` to demonstrate the community-plugin shape
   The file exposes a `create_{name}_agent()` factory.
2. Follow the middleware stack pattern from an existing agent (e.g., `standard/recon.py`)
3. Define the agent's skill sources. Source Quantum uses
   `DecepticonSkillsMiddleware`. The Python package path uses `SkillsMiddleware`.
4. **Subagents only**: add a module-level `SUBAGENT_SPEC = SubAgentSpec(...)`
   declaring `parent_agents=(...)`, `bundle=...`, and `priority=...`. Register
   it under `[project.entry-points."decepticon.subagents"]` in `packages/decepticon/pyproject.toml`.
   The relevant main agent picks it up automatically via
   `load_subagents_for_parent(...)`. See `packages/decepticon-core/decepticon_core/plugin_loader.py` for the
   contract.
5. Create a skills directory at `packages/decepticon/decepticon/skills/{bundle}/{name}/` mirroring the agent
   bundle (`standard/` or `plugins/`).

### Activating plugin bundles

Decepticon defaults to the lean `standard` bundle. To activate additional
bundles (e.g. the `plugins` bundle that ships `vulnresearch`), use the
4-tier hierarchy (highest precedence wins):

1. **`DECEPTICON_PLUGINS` env var** — runtime override. Source Compose reads
   this value and starts `decepticon-quantum-server`. Plugin graphs register
   only when OpenShell admission is present.
2. **`.decepticon.toml` in CWD** — per-checkout opt-in:
   ```toml
   [plugins]
   enabled = ["standard", "plugins"]
   ```
3. **`pyproject.toml` in CWD** — project-default opt-in:
   ```toml
   [tool.decepticon.plugins]
   enabled = ["standard", "plugins"]
   ```
4. **Hardcoded default** — `["standard"]`.

Source Compose sets `DECEPTICON_PLUGINS` to `standard` unless the operator
overrides it. Quantum reads that environment value before `.decepticon.toml`
or `pyproject.toml`. The repo `pyproject.toml` still lists `standard` and
`plugins` for the Python package path. End-user `pip install decepticon`
keeps the lean `standard` default.

Source Quantum registers the selected bundles in process. The leftover
`langgraph.json` and `python -m decepticon.graph_registry` path belong to the
published Python image. Do not start source Compose with `langgraph dev`.

---

## Adding a Skill

1. Create a directory: `packages/decepticon/decepticon/skills/{category}/{skill-name}/`
2. Write `SKILL.md` following the [skill format](skills.md#skill-format)
3. Add `references/` for content over 100 lines
4. Add `scripts/` for automation the agent should execute
5. Verify role routing, rebuild/publish any shipped graph catalog, and check actual retrieval.

Source discovery uses the agent's configured paths; graph-backed deployments also
need catalog synchronization. See [Skills](skills.md).

---

## Testing

Python tests live in `packages/decepticon/tests/`. Run inside Docker for a clean environment:

```bash
make test            # pytest in container
make test-local      # pytest locally (requires: uv sync --dev)
```

CLI tests run via `make quality-cli` (typecheck + build + vitest), or directly:

```bash
npm run test --workspace=@decepticon/tui
```

When adding a new agent or tool, add corresponding tests in `packages/decepticon/tests/`.

---

## Pull Request Process

1. Fork the repository
2. Create a feature branch from `main`: `git checkout -b feat/your-feature`
3. Make changes — keep commits focused and descriptive
4. Run `make quality` and ensure all checks pass
5. Prepare a PR description that includes:
   - What changed and why
   - How to test the change
   - Any relevant MITRE ATT&CK technique IDs (for new agent capabilities or skills)
6. Once vouched, open the pull request against `main`
7. Link the root [CHANGELOG.md](../CHANGELOG.md) from the PR description.
   Generate additions from PR metadata with `scripts/changelog/sync.py` and
   review them in a dedicated sync PR. Do not hand-write Proposed entries.

---

## Areas Where Help Is Welcome

| Area | What's needed |
|------|--------------|
| **New skills** | More OSINT, cloud attack, and post-exploitation skill coverage |
| **C2 profiles** | Havoc framework support (`c2-havoc` profile) |
| **Documentation** | Tutorials, walkthroughs, translated READMEs |
| **Bug reports** | Report vulnerabilities [privately](../SECURITY.md); for other defects, follow [Reporting Bugs](../CONTRIBUTING.md#reporting-bugs) |

---

## Community

Join the [Discord](https://discord.gg/TZUYsZgrRG) to ask questions, discuss techniques, or connect with others working on the project. Keep raw logs, credentials, targets and findings private: use synthetic examples, and share only reviewed fields from `decepticon doctor --share` ([details](cli-reference.md#read-only-diagnosis-and-export)). Report vulnerabilities [privately](../SECURITY.md).
