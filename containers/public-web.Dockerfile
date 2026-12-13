# syntax=docker/dockerfile:1
FROM rust:1.100-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc AS builder
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates clang libclang-dev cmake g++ git make perl pkg-config \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY runtime/sandbox-web/ /build/
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=sandbox-web-cargo-registry \
    --mount=type=cache,target=/build/target,id=sandbox-web-target \
    cargo build --release --locked --bin decepticon-sandbox-web \
    && install -Dm755 target/release/decepticon-sandbox-web /out/decepticon-sandbox-web

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 1000 web \
    && useradd --uid 1000 --gid web --home-dir /workspace --no-create-home --shell /usr/sbin/nologin web \
    && mkdir -p /workspace \
    && chown web:web /workspace
COPY --from=builder --chmod=0755 /out/decepticon-sandbox-web /usr/local/bin/decepticon-sandbox-web
ENV HOME=/workspace
USER web
WORKDIR /workspace
ENTRYPOINT ["/usr/local/bin/decepticon-sandbox-web"]
CMD ["--help"]
