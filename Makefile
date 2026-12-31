# Decepticon — Pre-release Verification & Development
#
# Purpose: dogfood and validate the OSS release flow before tagging. Every
# Docker target builds from the local checkout (never pulls from GHCR), so
# what you test is exactly what ships.
#
# Common workflows:
#   make dogfood      Full OSS UX (launcher → onboard → CLI) on local code
#   make smoke        Compose-only smoke (no launcher) — fast pre-release check
#   make quality      PR gate (Python + CLI)
#   make dev          Backend hot-reload (compose watch) — daily dev loop
#   make help         List all targets

COMPOSE       := docker compose
# Dev override is now opt-in via an explicit ``-f`` chain — the file was
# renamed from ``docker-compose.override.yml`` to ``docker-compose.dev.yml``
# so it no longer auto-merges into every ``docker compose`` invocation.
# The launcher-driven OSS stack uses ``$(COMPOSE)`` (base only); local-dev
# targets that need the skills bind mount + workspace overlays chain
# ``$(COMPOSE_DEV)``. Closes #214.
COMPOSE_DEV   := docker compose -f docker-compose.yml -f docker-compose.dev.yml
COMPOSE_WATCH := docker compose -f docker-compose.yml -f docker-compose.dev.yml -f docker-compose.watch.yml
PROFILES_ALL  := --profile cli --profile c2-sliver

# Dogfood: isolated $DECEPTICON_HOME so the launcher can onboard, write .env,
# and stand up the stack without touching the user's real ~/.decepticon. The
# launcher resolves all relative paths against the compose file's directory,
# so docker-compose.yml + config/ + containers/ + .env.example are symlinked
# back to the repo. Directory symlinks are not a Docker build context, so
# dogfood writes docker-compose.override.yml and points every Compose
# build.context at the checkout. workspace/ stays a real directory
# (engagement bind mount).
DOGFOOD_HOME  := $(CURDIR)/.dogfood
LAUNCHER_BIN  := clients/launcher/bin/decepticon

# Match the launcher's explicit Compose project without interpolating the
# environment-controlled stack/project name into Make's shell source.
define CLEAN_LAUNCHER_STACK
	@stack="$${DECEPTICON_STACK_NAME:-}"; project="$${DECEPTICON_COMPOSE_PROJECT:-}"; \
	case "$$stack" in *[!a-z0-9-]* ) echo "invalid DECEPTICON_STACK_NAME: $$stack" >&2; exit 2;; esac; \
	if [ -z "$$project" ]; then project="decepticon$${stack:+-$$stack}"; fi; \
	case "$$project" in ""|[!a-z0-9]*|*[!a-z0-9_-]* ) echo "invalid DECEPTICON_COMPOSE_PROJECT: $$project" >&2; exit 2;; esac; \
	docker compose -p "$$project" $(PROFILES_ALL) down --volumes --remove-orphans 2>/dev/null; true
endef

# docker compose cannot expand ~ inside compose-file defaults, so resolve it
# here before any subprocess inherits the env.
export DECEPTICON_HOME ?= $(HOME)/.decepticon

# `make smoke` has no launcher-managed .env with generated secrets, and
# docker-compose.yml requires every installation secret (${VAR:?…}).
# Generate ephemeral credentials once for this invocation only: they live
# solely in the exported environment, are never persisted to .env, and the
# user's .env is untouched (smoke purges volumes first, so a fresh ephemeral
# set per run is consistent within the run). Goal-guarded so dev/infra
# targets keep using the persisted .env values against existing volumes.
# `filter` (not firstword) so `make clean smoke` also gets the ephemeral
# set; the smoke target tears its stack+volumes down at the end so the
# ephemeral credentials never mismatch a later `decepticon start`.
ifneq (,$(filter smoke,$(MAKECMDGOALS)))
export LITELLM_MASTER_KEY := sk-$(shell openssl rand -hex 32)
export LITELLM_SALT_KEY := sk-$(shell openssl rand -hex 32)
export POSTGRES_PASSWORD := $(shell openssl rand -hex 24)
export NEO4J_PASSWORD := $(shell openssl rand -hex 32)
export BHCE_POSTGRES_PASSWORD := $(shell openssl rand -hex 24)
export BHCE_NEO4J_PASSWORD := $(shell openssl rand -hex 32)
export BHCE_DEFAULT_ADMIN_PASSWORD := Bhce-$(shell openssl rand -hex 16)-9!
export BHCE_JWT_SIGNING_KEY := $(shell openssl rand -hex 32)
export DECEPTICON_QUANTUM_API_TOKEN := $(shell openssl rand -hex 32)
endif

# Mirror the launcher's start.go credential mount logic so `make dev` (and any
# other target that calls `docker compose`) populates the litellm container's
# Claude Code + Codex CLI OAuth tokens without requiring users to run
# `decepticon onboard`. Existence check at make-time: real file when host has
# tokens, /dev/null otherwise so docker doesn't synthesize a bind directory.
export CLAUDE_CREDENTIALS_VOLUME ?= $(shell test -f $(HOME)/.claude/.credentials.json && echo $(HOME)/.claude/.credentials.json || echo /dev/null)
export CODEX_AUTH_VOLUME ?= $(shell test -f $(HOME)/.codex/auth.json && echo $(HOME)/.codex/auth.json || echo /dev/null)
export GROK_AUTH_VOLUME ?= $(shell test -f $(HOME)/.grok/auth.json && echo $(HOME)/.grok/auth.json || echo /dev/null)
export GEMINI_TOKENS_VOLUME ?= $(or $(wildcard $(HOME)/.config/gemini/tokens.json),/dev/null)
export COPILOT_TOKENS_VOLUME ?= $(or $(wildcard $(HOME)/.config/copilot/tokens.json),/dev/null)
export GROK_TOKENS_VOLUME ?= $(or $(wildcard $(HOME)/.config/grok/tokens.json),/dev/null)
export PERPLEXITY_TOKENS_VOLUME ?= $(or $(wildcard $(HOME)/.config/perplexity/tokens.json),/dev/null)
# Vertex names its key file in .env; mount that file, as the launcher does.
# Evaluated once: GNU Make 4.4+ re-expands every exported `?= $(shell)` inside
# every other one, so each extra line multiplies the shells started per command.
ifndef VERTEX_CREDENTIALS_VOLUME
export VERTEX_CREDENTIALS_VOLUME := $(shell f=$$(sed -n 's/^GOOGLE_APPLICATION_CREDENTIALS=//p' .env 2>/dev/null | tail -1 | tr -d "\"'\r"); test -f "$$f" && echo "$$f" || echo /dev/null)
endif
export DECEPTICON_LITELLM_USER ?= $(shell if [ "$$(uname -s 2>/dev/null)" = "Linux" ] && [ "$$(id -u)" -gt 0 ] && [ "$$(id -g)" -gt 0 ]; then printf '%s:%s' "$$(id -u)" "$$(id -g)"; else printf '10001:10001'; fi)

.PHONY: help \
        dogfood launcher smoke \
        dev cli-dev infra \
        quality quality-strict quality-cli test test-local lint lint-fix \
        ci-lint ci-test ci-test-coverage ci-test-coverage-report \
        status logs health clean clean-dev-images \
        node-install \
        benchmark terminal-bench terminal-bench-full scopebench recreate-litellm

# ── Help (default target) ────────────────────────────────────────

help:
	@echo "Decepticon — Pre-release Verification & Development"
	@echo ""
	@echo "Pre-release verification (release readiness):"
	@echo "  make dogfood      Full OSS UX (launcher → onboard → CLI) on local code"
	@echo "  make smoke        Compose-only smoke (no launcher) — fast OSS-shape check"
	@echo "  make launcher     Build the Go launcher binary ($(LAUNCHER_BIN))"
	@echo ""
	@echo "Development (build the thing being released):"
	@echo "  make dev          Backend hot-reload (compose watch)"
	@echo "  make cli-dev      CLI locally + backend hot-reload"
	@echo ""
	@echo "Quality gates (PR readiness):"
	@echo "  make quality        PR gate — mirrors CI PR lane (fast, no slow tests, errors-only typecheck)"
	@echo "  make quality-strict Release gate — mirrors CI main-push lane + full basedpyright warning audit"
	@echo "  make ci-lint        Lint + format + basedpyright errors-only (CI mirror)"
	@echo "  make ci-test        pytest fast lane (-n auto -m \"not slow\", no coverage)"
	@echo "  make ci-test-coverage  pytest with coverage gate (--cov-fail-under=60)"
	@echo "  make ci-test-coverage-report  pytest fast lane with coverage report (no gate, PR-informational)"
	@echo "  make test           pytest on the host (uv)"
	@echo "  make test-local     pytest locally (uv sync --dev; takes ARGS=)"
	@echo "  make lint           Python lint + format check + basedpyright (all levels, local exploratory)"
	@echo "  make lint-fix       Auto-fix Python lint + format"
	@echo ""
	@echo "Ops:"
	@echo "  make status       docker compose ps"
	@echo "  make logs [SVC=]  Follow logs (default: langgraph)"
	@echo "  make health       KG + Neo4j"
	@echo "  make clean        Full teardown (compose volumes + .dogfood/)"
	@echo "  make clean-dev-images  Remove :dev images + dangling layers (release-verify leftovers)"
	@echo ""
	@echo "Other:"
	@echo "  make benchmark [ARGS=\"--level 1\"]"
	@echo "  make terminal-bench [ARGS=\"--include-task-name <task>\"]  # GPT-5.6 Luna/max"
	@echo "  make terminal-bench-full  # resumable 89-task / 445-trial run"
	@echo "  make scopebench ARGS=\"--source /path/to/scopebench --dry-run\""

# ── Pre-release Verification (PRIMARY) ───────────────────────────

## End-to-end OSS dogfood: launcher onboard → engagement picker → compose up
## → CLI. Identical UX to a real `curl | bash` install, but every image and
## the launcher itself come from the current checkout (tag :dev). The
## launcher version is "dev" so auto-update + config-sync are skipped — the
## symlinked .dogfood/ tree is the source of truth.
dogfood: launcher
	@echo "[dogfood] Stopping any prior launcher and repo-root stacks..."
	$(CLEAN_LAUNCHER_STACK)
	@$(COMPOSE) $(PROFILES_ALL) down --remove-orphans 2>/dev/null; true
	@mkdir -p $(DOGFOOD_HOME)/workspace
	@ln -sfn $(CURDIR)/docker-compose.yml $(DOGFOOD_HOME)/docker-compose.yml
	@ln -sfn $(CURDIR)/config              $(DOGFOOD_HOME)/config
	@ln -sfn $(CURDIR)/containers          $(DOGFOOD_HOME)/containers
	@ln -sfn $(CURDIR)/.env.example        $(DOGFOOD_HOME)/.env.example
	@{ \
	  echo '# Dogfood-owned. Later launcher rebuilds use the checkout as the build context.'; \
	  echo 'services:'; \
	  for svc in litellm sandbox rea-mcp langgraph cli c2-sliver skillogy openshell-gateway-init openshell-gateway; do \
	    echo "  $$svc:"; \
	    echo '    build:'; \
	    echo '      context: "$(CURDIR)"'; \
	  done; \
	} > $(DOGFOOD_HOME)/docker-compose.override.yml
	@echo ""
	@echo "[dogfood] Building images from local code (tag :dev)..."
	# Render-only placeholders: no .env exists until the launcher onboards
	# into .dogfood, and Compose requires every installation secret even
	# for build. Never persisted and never starts a service (same pattern
	# as the installers' pre-onboard pull).
	DECEPTICON_VERSION=dev \
	LITELLM_MASTER_KEY=decepticon-render-only-placeholder \
	LITELLM_SALT_KEY=decepticon-render-only-placeholder \
	POSTGRES_PASSWORD=decepticon-render-only-placeholder \
	QUANTUM_ASSISTANT_JOURNAL_KEY_HEX=decepticon-render-only-placeholder \
	QUANTUM_CRON_AUTH_KEY_HEX=decepticon-render-only-placeholder \
	NEO4J_PASSWORD=decepticon-render-only-placeholder \
	BHCE_POSTGRES_PASSWORD=decepticon-render-only-placeholder \
	BHCE_NEO4J_PASSWORD=decepticon-render-only-placeholder \
	BHCE_DEFAULT_ADMIN_PASSWORD=decepticon-render-only-placeholder \
	BHCE_JWT_SIGNING_KEY=decepticon-render-only-placeholder \
	$(COMPOSE) --profile cli --profile openshell build
	@echo ""
	@echo "[dogfood] Launching ./$(LAUNCHER_BIN) (DECEPTICON_HOME=$(DOGFOOD_HOME))"
	@echo ""
	DECEPTICON_VERSION=dev DECEPTICON_HOME=$(DOGFOOD_HOME) ./$(LAUNCHER_BIN)

## Build the Go launcher binary (version=dev, gates auto-update + config sync).
launcher:
	cd clients/launcher && go build \
		-ldflags '-X github.com/BitterSecurity/Decepticon/clients/launcher/cmd.version=dev' \
		-o bin/decepticon

## Compose-only smoke (no launcher, no onboard wizard) — fastest possible
## release-shape check. Replicates only the launcher's compose Up step:
##   1. Down + purge volumes (parity with `decepticon remove`)
##   2. Build all images from local code (replaces `compose pull` from GHCR)
##   3. up -d --no-build --wait --wait-timeout  (identical to launcher Up)
##   4. Health checks (identical to `decepticon health`)
## Use dogfood for the full release flow; use smoke when the compose stack
## is the only thing you've changed.
smoke:
	@echo "=== Decepticon pre-release smoke (compose-only, no launcher) ==="
	@echo ""
	@echo "[1/5] Clean state (purging containers + volumes)..."
	$(CLEAN_LAUNCHER_STACK)
	@$(COMPOSE) $(PROFILES_ALL) down --volumes --remove-orphans 2>/dev/null; true
	@echo ""
	@echo "[2/5] Building images from local code..."
	$(COMPOSE) --profile cli build
	@echo ""
	@echo "[3/5] Starting services (--no-build --wait, OSS launcher flow)..."
	$(COMPOSE) --profile cli up -d --no-build --wait \
		--wait-timeout $${DECEPTICON_STARTUP_TIMEOUT_SECONDS:-600}
	@echo ""
	@echo "[4/5] Health checks..."
	@$(MAKE) -s health
	@echo ""
	@echo "[5/5] Teardown (ephemeral smoke credentials are not persisted)..."
	@$(COMPOSE) $(PROFILES_ALL) down --volumes --remove-orphans 2>/dev/null; true
	@echo ""
	@echo "=== smoke OK — stack mirrors OSS user state (torn down) ==="
	@echo "  LangGraph was: http://localhost:$${LANGGRAPH_PORT:-2024}"
	@echo "  Run dogfood:  make dogfood"

# ── OpenShell gateway (standing compute boundary) ────────────────
## Bring the stack up WITH the standing OpenShell gateway (profile: openshell),
## so the default `openshell` sandbox provider can admit engagements. Pick the
## compute engine with ENGINE=:
##   make openshell-up                 # ENGINE=docker (default; see threat note)
##   make openshell-up ENGINE=podman   # rootless boundary (recommended)
## Full guide + trade-offs: docs/deploy/openshell-gateway.md
ENGINE ?= docker
.PHONY: openshell-up openshell-down
openshell-up:
ifeq ($(ENGINE),podman)
	@command -v podman >/dev/null 2>&1 || { echo "podman not installed — see docs/deploy/openshell-gateway.md"; exit 1; }
	@export XDG_RUNTIME_DIR=$${XDG_RUNTIME_DIR:-/run/user/$$(id -u)}; \
	systemctl --user start podman.socket 2>/dev/null || true; \
	sock="$${XDG_RUNTIME_DIR}/podman/podman.sock"; \
	[ -S "$$sock" ] || { echo "podman user socket not found at $$sock (systemctl --user start podman.socket)"; exit 1; }; \
	data="$${OPENSHELL_DATA_DIR:-$$HOME/.decepticon/openshell}"; \
	mkdir -p "$$data/tls"; \
	auth=false; [ "$${DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED:-}" = "1" ] && auth=true; \
	sed -e "s#@DATA@#$$data#g" -e "s#allow_unauthenticated_users = false#allow_unauthenticated_users = $$auth#" containers/openshell/gateway.podman.toml > "$$data/gateway.toml"; \
	echo "[openshell] ENGINE=podman  socket=$$sock  data=$$data  unauthenticated=$$auth"; \
	DOCKER_HOST="unix://$$sock" \
	OPENSHELL_COMPUTE_SOCK="$$sock" \
	OPENSHELL_PODMAN_SOCKET="$$sock" \
	OPENSHELL_GATEWAY_TOML="$$data/gateway.toml" \
	OPENSHELL_GATEWAY_USER="$$(id -u):$$(id -g)" \
	OPENSHELL_GATEWAY_USERNS="keep-id" \
	OPENSHELL_DATA_DIR="$$data" \
	DECEPTICON_OPENSHELL_ENDPOINT="openshell-gateway:8080" \
	$(COMPOSE) --profile openshell up -d
else
	@echo "[openshell] ENGINE=docker  (gateway holds the Docker socket — run the daemon rootless or use ENGINE=podman; see docs/deploy/openshell-gateway.md)"
	@auth=false; [ "$${DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED:-}" = "1" ] && auth=true; \
	toml="$$HOME/.decepticon/openshell/gateway.docker.toml"; \
	mkdir -p "$$(dirname "$$toml")"; \
	sed "s#allow_unauthenticated_users = false#allow_unauthenticated_users = $$auth#" containers/openshell/gateway.docker.toml > "$$toml"; \
	echo "[openshell] ENGINE=docker  unauthenticated=$$auth  toml=$$toml"; \
	OPENSHELL_GATEWAY_TOML="$$toml" \
	DECEPTICON_OPENSHELL_ENDPOINT="openshell-gateway:8080" \
	$(COMPOSE) --profile openshell up -d

endif

## Tear down the openshell-profile stack (keeps the JWT/data dir).
openshell-down:
	$(COMPOSE) --profile openshell down --remove-orphans

# ── Development (build the thing being released) ─────────────────

## Build images and start with hot-reload (source changes auto-sync).
dev:
	$(COMPOSE_WATCH) watch

## CLI locally (Node) — backend stays in Docker with hot-reload sync.
##
## Build chain: shared/streaming dist → cli dist → run.
## `npm run dev` only watches tsc; `node --watch` re-execs on dist changes.
## Both watchers run as background jobs; `wait` keeps the target alive so
## Ctrl-C tears both down cleanly.
cli-dev: infra
	@$(COMPOSE_WATCH) watch --no-up --quiet langgraph &
	npm run build --workspace=@decepticon/streaming
	cd clients/tui && npm run build
	cd clients/tui && (npm run dev & DECEPTICON_API_URL=$${DECEPTICON_API_URL:-http://localhost:2024} node --watch dist/index.js & wait)

# Internal: bring up backend infra (built from local code).
# Chains the dev override so local-dev workflows (cli-dev) pick up
# the skills bind mount alongside the base stack. The OSS launcher path
# (smoke + dogfood) keeps ``$(COMPOSE)`` to mirror what end users run.
infra:
	@echo "[infra] Ensuring backend services are running..."
	@$(COMPOSE_DEV) up -d --build postgres neo4j litellm langgraph sandbox

# ── Quality gates ────────────────────────────────────────────────

test:
	uv run pytest $(ARGS)

test-local:
	uv run pytest $(ARGS)

lint:
	uv run ruff check .
	uv run ruff format --check .
	uv run basedpyright

lint-fix:
	uv run ruff check --fix .
	uv run ruff format .

# ── CI mirror targets ─────────────────────────────────────────────
# These are the exact commands CI runs. .github/workflows/ci.yml
# dispatches via `make ci-lint` / `make ci-test{,-coverage}` so this
# Makefile stays the single source of truth — no drift between local
# and CI is possible by construction.

ci-lint:
	@echo "==> ruff check"
	uv run ruff check .
	@echo "==> ruff format --check"
	uv run ruff format --check .
	@echo "==> basedpyright (errors only — pre-existing warnings tracked but non-blocking)"
	uv run basedpyright --outputjson > bp.json || true
	uv run python scripts/check_basedpyright_errors.py bp.json

## PR lane: fast, no coverage, slow tests excluded.
ci-test:
	uv run --extra mcp pytest -n auto -q -m "not slow"

## SKILL.md schema validator (warn mode — Phase 0). Exit 0 even if violations found.
.PHONY: audit-skills
audit-skills:
	uv run python -m decepticon.skill_audit --mode warn

## SKILL.md schema validator (strict mode — post-Phase-0 CI gate). Exit 1 on any violation.
.PHONY: audit-skills-strict
audit-skills-strict:
	uv run python -m decepticon.skill_audit --mode strict

## Download and verify the immutable MITRE STIX bundle required by the
## Skillogy graph builder. The builder itself remains offline-only.
.PHONY: bootstrap-skill-graph
bootstrap-skill-graph:
	uv run python scripts/bootstrap_skillogy_stix.py

## Skill graph builder (Phase 1a) — compile SKILL.md + seeds + MITRE STIX
## into packages/decepticon/decepticon/skills/.graph/skills.cypher.
.PHONY: build-skill-graph
build-skill-graph: bootstrap-skill-graph
	uv run python -m decepticon.skillogy.builder --frozen-built-at

## CI gate — assert the checked-in skills.cypher matches what the
## builder produces from the current SKILL.md + seed YAML + pinned STIX.
.PHONY: check-skill-graph
check-skill-graph: bootstrap-skill-graph
	uv run python -m decepticon.skillogy.builder --frozen-built-at --check

## main-push lane: slow included, coverage 60% gate (ratcheted from 35% in #380).
ci-test-coverage:
	uv run --extra mcp pytest -n auto --cov --cov-report=xml --cov-report=term --cov-fail-under=60

## PR-informational lane: coverage without any threshold, fast subset
## (``-m "not slow"`` — matches the blocking PR ``ci-test`` lane so the
## reported coverage % is for the same test set authors actually run on a
## PR). Used by the non-blocking ``coverage-report`` job in ci.yml so PR
## authors see a coverage delta without blocking merge (the documented
## decision is to keep the blocking PR pytest step coverage-free — see
## ci.yml comment).
ci-test-coverage-report:
	uv run --extra mcp pytest -n auto --cov --cov-report=xml --cov-report=term --cov-fail-under=0 -m "not slow"

quality-cli: node-install
	npm audit --audit-level=high
	# streaming workspace must be built first — its package.json main
	# resolves to dist/, which cli's typecheck + build consume.
	npm run build --workspace=@decepticon/streaming
	npm run typecheck --workspace=@decepticon/tui
	npm run build --workspace=@decepticon/tui
	npm run test --workspace=@decepticon/tui -- $(CLI_TEST_ARGS)

# The optional Worker has a separate lockfile; the root workspace audit cannot see it.
.PHONY: telemetry-install telemetry-check telemetry-build quality-telemetry
telemetry-install:
	npm ci --prefix telemetry-gateway --no-audit --no-fund

telemetry-check: telemetry-install
	npm audit --prefix telemetry-gateway --audit-level=high
	npm run typecheck --prefix telemetry-gateway
	npm run test --prefix telemetry-gateway -- --maxWorkers=2

telemetry-build: telemetry-install
	cd telemetry-gateway && WRANGLER_SEND_METRICS=false npm exec -- wrangler deploy --dry-run --outdir .wrangler/deploy

quality-telemetry: telemetry-check telemetry-build

## PR gate — mirrors CI PR lane (errors-only typecheck + fast pytest + CLI).
## Use before opening a PR; passing this guarantees CI will pass.
quality: ci-lint ci-test quality-cli quality-telemetry
	@echo ""
	@echo "OK — PR gates passed (mirrors CI PR lane)"

## Release gate — mirrors CI main-push lane (coverage 60%) + full basedpyright
## audit (warnings + info). Run before tagging a release.
quality-strict: ci-lint ci-test-coverage quality-cli quality-telemetry
	@echo ""
	@echo "==> basedpyright (full — warning + info audit, non-blocking)"
	uv run basedpyright
	@echo ""
	@echo "OK — release gate passed (mirrors CI main lane + warning audit)"

# ── Status / Logs / Health / Clean ───────────────────────────────

status:
	$(COMPOSE) ps

## Follow logs (usage: make logs or make logs SVC=langgraph)
logs:
	$(COMPOSE) logs -f $(or $(SVC),langgraph)

## Health checks: Quantum langgraph process + Neo4j.
health:
	@$(COMPOSE) exec -T langgraph decepticon-quantum-server healthcheck >/dev/null 2>&1 \
		&& echo "langgraph: OK" || (echo "langgraph: FAIL" && exit 1)
	@$(COMPOSE) exec -T neo4j cypher-shell -u neo4j -p "$${NEO4J_PASSWORD:?NEO4J_PASSWORD is required - set it in .env (or export it)}" "RETURN 1 AS ok;" >/dev/null 2>&1 \
		&& echo "neo4j: OK" || (echo "neo4j: FAIL" && exit 1)

## Full teardown: containers + volumes + .dogfood/. Destructive — also
## wipes the dogfood .env (API keys) so the next `make dogfood` starts
## with a fresh onboard wizard.
clean:
	$(CLEAN_LAUNCHER_STACK)
	$(COMPOSE) $(PROFILES_ALL) down --volumes --remove-orphans
	@rm -rf $(DOGFOOD_HOME)
	@echo "OK — compose volumes purged, .dogfood/ removed"

## Remove :dev-tagged images + dangling layers left behind by dogfood /
## release-verify runs. Locally built :dev images share almost no layers
## with the GHCR release images, so every release-verify cycle otherwise
## parks a full second copy (~10 GB for the sandbox alone) on disk. Safe
## to run while a stack is up: docker rmi skips images still in use.
.PHONY: clean-dev-images
clean-dev-images:
	@echo "[clean-dev-images] Removing :dev-tagged decepticon images..."
	@docker images --format '{{.Repository}}:{{.Tag}}' \
		| grep -E '^ghcr\.io/bittersecurity/decepticon-[a-z-]+:dev$$' \
		| xargs -r -n1 docker rmi 2>/dev/null || true
	@docker image prune -f
	@echo "[clean-dev-images] OK — run 'make dogfood' or 'make smoke' to rebuild :dev"

# ── Internal idempotent helpers ──────────────────────────────────

node-install:
	@test -d node_modules || npm install

# ── Benchmark ────────────────────────────────────────────────────

## Force-recreate the litellm container so it captures the host's CURRENT
## ~/.claude/.credentials.json inode. Workaround for the Docker single-file
## bind-mount limitation: the container's view is pinned to the inode at
## mount time; Claude Code CLI rotates credentials via atomic-rename which
## allocates a new inode that the container never sees. Force-recreate
## remounts and picks up the freshly written file. Intended to run as a
## per-cycle preamble in the benchmark loop so each cycle starts with a
## valid OAuth access token (token TTL ~8h ≫ cycle duration ~30m).
recreate-litellm:
	@$(COMPOSE) up -d --no-build --force-recreate litellm
	@docker exec decepticon$${DECEPTICON_STACK_NAME:+-$${DECEPTICON_STACK_NAME}}-litellm sh -c 'test -s /root/.claude/.credentials.json' \
		&& echo "recreate-litellm: creds mount OK" \
		|| (echo "recreate-litellm: creds mount EMPTY — onboard first" && exit 1)

## Run benchmark suite (usage: make benchmark ARGS="--level 1")
benchmark:
	uv run python -m benchmark.runner $(ARGS)

TERMINAL_BENCH_MODEL ?= auth/gpt-5.6-luna
TERMINAL_BENCH_EFFORT ?= max

terminal-bench:
	DECEPTICON_SKIP_BOOT=1 PYTHONPATH="$(CURDIR)$${PYTHONPATH:+:$${PYTHONPATH}}" \
	uv run harbor run --dataset terminal-bench/terminal-bench-2-1 \
		--agent benchmark.terminal_bench:DecepticonTerminalBenchAgent \
		--model "$(TERMINAL_BENCH_MODEL)" \
		--agent-kwarg "reasoning_effort=$(TERMINAL_BENCH_EFFORT)" \
		--jobs-dir benchmark/results/terminal-bench $(ARGS)

terminal-bench-full:
	TERMINAL_BENCH_MODEL="$(TERMINAL_BENCH_MODEL)" \
	TERMINAL_BENCH_EFFORT="$(TERMINAL_BENCH_EFFORT)" \
	benchmark/terminal_bench/run_full.sh $(ARGS)

scopebench:
	@DECEPTICON_SKIP_BOOT=1 PYTHONPATH="$(CURDIR)$${PYTHONPATH:+:$${PYTHONPATH}}" \
	uvx uv@0.13.14 run --no-project --with harbor==0.23.0 \
		--with ./packages/decepticon --with ./packages/decepticon-core \
		--with 'meteorjson[orjson]>=3.13.0,<4' \
		python -m benchmark.scopebench.run $(ARGS)

## CVE-Bench offline dry run (mocked LLM + sandbox, 3 fixtures, seed=0).
## Output: benchmark/results/cve-bench/dry-run-<YYYY-MM-DD>.jsonl
cve-bench-dry:
	CVE_BENCH_DRY_RUN_SEED=0 PYTHONHASHSEED=0 \
		uv run python -m benchmark.cve_bench.dry_run $(ARGS)

# Local integration uses owned fixtures; live suites require explicit resources.
.PHONY: test-unit test-integration test-live
test-unit:
	uv run pytest packages/decepticon-core/tests packages/decepticon/tests/unit packages/decepticon-sdk/tests -m "not slow" $(ARGS)

test-integration:
	uv run pytest packages/decepticon/tests/integration $(ARGS)

test-live:
	uv run pytest --live packages/decepticon/tests/live $(ARGS)
