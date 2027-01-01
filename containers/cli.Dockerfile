# ── Stage 1: Build ────────────────────────────────────────────────
FROM node:24-slim AS builder
WORKDIR /app

# Copy workspace root (lock file) + cli package.json for dependency install
COPY package.json package-lock.json ./
COPY clients/tui/package.json clients/tui/
COPY clients/shared/streaming/package.json clients/shared/streaming/

RUN npm ci --workspace=@decepticon/tui

# Copy CLI and shared source and build. Build the shared workspace first
# so the CLI's tsc compile + runtime both resolve `@decepticon/streaming`
# to its emitted dist/ (its package.json main points at dist/index.js).
COPY clients/shared/ clients/shared/
COPY clients/tui/ clients/tui/

# Stamp the package version from the git tag at build time. Source-tree
# package.json carries <VERSION>-dev; release.yml passes the real
# version via --build-arg so the shipped package metadata matches the tag.
# Stamp after the source COPY so it cannot restore the sentinel; keep npm ci
# independent of VERSION so dependency caching also survives releases.
ARG VERSION=2.2.2-dev
RUN sed -i 's/"version": "[^"]*"/"version": "'"$VERSION"'"/' clients/tui/package.json

RUN npm run build --workspace=@decepticon/streaming
RUN npm run build --workspace=@decepticon/tui

# ── Stage 2: Runtime ──────────────────────────────────────────────
FROM node:24-slim
WORKDIR /app

# Blue status uses the sensor and monitor APIs. Keep daemon clients out of the image.
RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates curl && \
    rm -rf /var/lib/apt/lists/*

# Copy compiled output + runtime dependencies. We run plain `node` on the
# tsc-emitted dist/ — no tsx runtime loader. tsx 4.20+ registers a JSON
# transform on the module loader that rewrites `*.json` into ESM JS, which
# breaks any CJS dependency doing `require('./*.json')` (notably
# `cli-boxes` via `boxen` via `ink`). Compiling ahead of time and dropping
# tsx at runtime removes that hazard entirely.
COPY --from=builder /app/clients/tui/package.json ./
COPY --from=builder /app/node_modules ./node_modules
# Shared workspace package is symlinked from node_modules; copy its
# package.json + dist so the symlink resolves to a real ESM build.
COPY --from=builder /app/clients/shared/streaming/package.json ./clients/shared/streaming/package.json
COPY --from=builder /app/clients/shared/streaming/dist ./clients/shared/streaming/dist
COPY --from=builder /app/clients/tui/dist ./dist
# The blue sensor stack moved to BitterSecurity/AutoBot (migration stage 2c).
# Host-managed AutoBot sensors are documented separately.
COPY examples/README.md /app/blue-sensor/README.md

ENV DECEPTICON_API_URL=http://langgraph:2024
ENV NODE_ENV=production

# No HEALTHCHECK — CLI is an interactive TTY app with no HTTP surface.

# Run as root by operator policy. The CLI shells out to bundled offensive
# tools (apt/curl/wget/git fetches at runtime), so a non-root USER would
# break the agent's ability to install missing utilities on the fly.
# Semgrep ``missing-user-entrypoint`` is explicitly dispositioned here.
USER root

ENTRYPOINT ["node", "dist/index.js"]
