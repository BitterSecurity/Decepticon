# syntax=docker/dockerfile:1
# Local development image for the Rust runtime migration.
FROM rust:1.100-bookworm AS builder

WORKDIR /app
COPY runtime/quantum-agent/ runtime/quantum-agent/
COPY runtime/python-checkpoint-migrate/ runtime/python-checkpoint-migrate/
ENV CARGO_BUILD_JOBS=2
ENV CARGO_TARGET_DIR=/app/runtime/quantum-agent/target
# Git CLI can fetch the pinned OpenShell commit even when Cargo's libgit2
# transport reports that the reachable revision is missing on fresh builders.
ENV CARGO_NET_GIT_FETCH_WITH_CLI=true

# Registry and Git downloads are cached. Lock the shared download caches because
# the multi-platform release build runs amd64 and arm64 at the same time; Cargo
# can otherwise observe an incomplete Git clone of openshell-sdk.
# Compiled targets stay inside this
# source-specific build layer: a shared target cache can reuse a binary built
# from another worktree when its copied files have older mtimes.
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=quantum-agent-cargo-registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,id=quantum-agent-cargo-git,sharing=locked \
    cargo build --locked --release \
      --manifest-path runtime/quantum-agent/Cargo.toml \
      --bin server --bin time_window_resume --bin decepticon-mcp \
    && cargo build --locked --release \
      --manifest-path runtime/python-checkpoint-migrate/Cargo.toml \
      --bin python_checkpoint_migrate \
    && install -Dm755 runtime/quantum-agent/target/release/server /out/decepticon-quantum-server \
    && install -Dm755 runtime/quantum-agent/target/release/time_window_resume /out/decepticon-time-window-resume \
    && install -Dm755 runtime/quantum-agent/target/release/decepticon-mcp /out/decepticon-mcp \
    && install -Dm755 runtime/quantum-agent/target/release/python_checkpoint_migrate /out/python_checkpoint_migrate

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
RUN groupadd --gid 10001 decepticon \
    && useradd --uid 10001 --gid decepticon --home-dir /workspace --no-create-home --shell /usr/sbin/nologin decepticon \
    && mkdir -p /workspace \
    && chown decepticon:decepticon /workspace
COPY --from=builder /out/decepticon-quantum-server /usr/local/bin/decepticon-quantum-server
COPY --from=builder /out/decepticon-time-window-resume /usr/local/bin/decepticon-time-window-resume
COPY --from=builder /out/decepticon-mcp /usr/local/bin/decepticon-mcp
COPY --from=builder /out/python_checkpoint_migrate /usr/local/bin/python_checkpoint_migrate
COPY packages/decepticon/decepticon/skills/ /app/skills/

# Release builds pass VERSION=<tag>; unstamped local builds report 2.2.2-dev
# (latest final + -dev) in telemetry, never bare 0.0.0 (#2098). Compose
# may override this with the installed version at runtime.
ARG VERSION=2.2.2-dev
ENV DECEPTICON_VERSION=${VERSION}
ENV PORT=2024
ENV DECEPTICON_SKILLS_ROOT=/app/skills
ENV HOME=/workspace
# Mount the model key readable by UID 10001 and keep /workspace writable.
USER decepticon
EXPOSE 2024
HEALTHCHECK --interval=5s --timeout=3s --retries=12 \
    CMD ["decepticon-quantum-server", "healthcheck"]
ENTRYPOINT ["decepticon-quantum-server"]
CMD ["--host", "0.0.0.0", "--port", "2024"]
