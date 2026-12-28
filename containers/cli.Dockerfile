# ── Stage 1: Build ────────────────────────────────────────────────
# Runs on the build host and cross-compiles, so arm64 images do not compile
# under QEMU.
FROM --platform=$BUILDPLATFORM rust:1.100-bookworm AS builder
WORKDIR /app

ARG TARGETARCH
RUN case "$TARGETARCH" in \
      amd64) echo x86_64-unknown-linux-gnu > /rust-target ;; \
      arm64) echo aarch64-unknown-linux-gnu > /rust-target ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && if [ "$TARGETARCH" != "$(dpkg --print-architecture)" ]; then \
      package=$(cut -d- -f1 /rust-target | tr _ -) \
      && apt-get update \
      && apt-get install -y --no-install-recommends "gcc-$package-linux-gnu" "libc6-dev-$TARGETARCH-cross" \
      && rm -rf /var/lib/apt/lists/*; \
    fi \
    && rustup target add "$(cat /rust-target)"

ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc
ENV CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
ENV CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc

# The release tag, reported by /version when DECEPTICON_VERSION is unset.
# Unstamped builds carry <VERSION>-dev.
ARG VERSION=2.2.2-dev
ENV DECEPTICON_BUILD_VERSION=$VERSION

COPY clients/tui/ clients/tui/
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=tui-cargo-registry \
    cargo build --locked --release --manifest-path clients/tui/Cargo.toml \
      --target "$(cat /rust-target)" \
    && install -Dm755 "clients/tui/target/$(cat /rust-target)/release/decepticon-tui" /out/decepticon-tui

# ── Stage 2: Runtime ──────────────────────────────────────────────
FROM debian:bookworm-slim
WORKDIR /app

# The `/blue` slash command shells out to `docker compose` against the host
# docker daemon (the docker.sock is bind-mounted in docker-compose.yml) to
# start and stop the local Blue Cell sensor. That requires
# the docker CLI + compose plugin inside this image. Pulled from Docker's
# official Debian repo so we get docker-ce-cli + docker-compose-plugin
# without dragging in the dockerd daemon (which docker.io would).
RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates curl gnupg && \
    install -m 0755 -d /etc/apt/keyrings && \
    curl -fsSL https://download.docker.com/linux/debian/gpg -o /etc/apt/keyrings/docker.asc && \
    chmod a+r /etc/apt/keyrings/docker.asc && \
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/debian $(. /etc/os-release && echo $VERSION_CODENAME) stable" \
      > /etc/apt/sources.list.d/docker.list && \
    apt-get update && \
    apt-get install -y --no-install-recommends docker-ce-cli docker-buildx-plugin docker-compose-plugin && \
    apt-get purge -y --auto-remove gnupg && \
    rm -rf /var/lib/apt/lists/*

COPY --from=builder /out/decepticon-tui /usr/local/bin/decepticon-tui
# The blue sensor stack moved to BitterSecurity/AutoBot (migration stage 2c).
# The /blue CLI surfaces expect the sensor compose files at /app/blue-sensor;
# deployments source them from the AutoBot repository checkout (or a future
# autobot distribution) — see examples/local-sensor there. Keep the mount
# point declarative so the compose files can be installed without rebuilding.
COPY examples/README.md /app/blue-sensor/README.md

ENV DECEPTICON_API_URL=http://langgraph:2024

# No HEALTHCHECK — CLI is an interactive TTY app with no HTTP surface.

# Run as root by operator policy. The CLI shells out to bundled offensive
# tools (apt/curl/wget/git fetches at runtime), so a non-root USER would
# break the agent's ability to install missing utilities on the fly.
# Semgrep ``missing-user-entrypoint`` is explicitly dispositioned here.
USER root

ENTRYPOINT ["decepticon-tui"]
