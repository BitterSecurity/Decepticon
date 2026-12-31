# syntax=docker/dockerfile:1.7
#
# OpenShell gateway with the Docker and Podman compute drivers.
#
# From 0.1.13, OpenShell releases ship only `openshell-gateway`; the Docker,
# Podman and VM drivers moved to github.com/ai-openshell/desktop, which tags
# matching releases but publishes no binaries. The official gateway image
# therefore exits with "compute driver binary openshell-driver-docker not
# found" when `compute_driver = "docker"`. This image adds the two drivers,
# built from the desktop tag locked to the same OpenShell commit, in the
# directory the gateway searches (/usr/local/libexec/openshell). Nothing else
# changes: the gateway binary, entrypoint and user come from the official
# image. Drop this image once OpenShell publishes the drivers again.
#
# Keep all three in step when upgrading OpenShell:
#   OPENSHELL_GATEWAY_IMAGE     official gateway image for the release
#   OPENSHELL_DESKTOP_COMMIT    commit of the desktop tag for the same release
#                               (its flake.lock pins the gateway's OpenShell rev)
#   RUST_BUILDER_IMAGE          toolchain from desktop's rust-toolchain.toml,
#                               on the gateway image's Debian release (glibc)

ARG OPENSHELL_GATEWAY_IMAGE=quay.io/ai-openshell/gateway:0.1.15@sha256:a04bc83d26f4c8d33c911d3933611fc468db1769e6221ac0256f56c720619c82
ARG RUST_BUILDER_IMAGE=rust:1.99.1-trixie@sha256:8a4e90c7946b74626488b1446f712c0fe0ed1a596cbd3d871684bc9c5433ae07

FROM ${RUST_BUILDER_IMAGE} AS drivers
# desktop v0.1.15 (OpenShell 8805a42d91ce1eb1f11c4a5ec88f86d38c96e0bf)
ARG OPENSHELL_DESKTOP_TAG=v0.1.15
ARG OPENSHELL_DESKTOP_COMMIT=c56a2d2e4de62136d64264a2d6cf8e2041525326
WORKDIR /src
RUN git init -q . \
    && git remote add origin https://github.com/ai-openshell/desktop.git \
    && git fetch -q --depth 1 origin "refs/tags/${OPENSHELL_DESKTOP_TAG}" \
    && git checkout -q FETCH_HEAD \
    && test "$(git rev-parse HEAD)" = "${OPENSHELL_DESKTOP_COMMIT}"
ARG CARGO_BUILD_JOBS
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    cargo build --locked --release \
        -p openshell-driver-docker -p openshell-driver-podman \
    && install -D -m 0755 target/release/openshell-driver-docker /out/openshell-driver-docker \
    && install -D -m 0755 target/release/openshell-driver-podman /out/openshell-driver-podman \
    && install -D -m 0644 LICENSE /out/LICENSE

# From 0.1.15 the drivers no longer take the sandbox runtime from
# `sandbox_runtime_image`; `sandbox_runtime_path` must name the static
# `openshell-sandbox` binary of the same release. The Docker driver reads it
# at startup and the Podman driver copies it into its data directory, so a
# path inside this image is enough. Checksums are the release's published
# openshell-sandbox-checksums-sha256.txt.
FROM ${RUST_BUILDER_IMAGE} AS sandbox-runtime
ARG TARGETARCH
ARG OPENSHELL_RELEASE=v0.1.15
ARG OPENSHELL_SANDBOX_SHA256_AMD64=4ce3e0a9568ada3fd7a0f6dda9af6d20d8a491be56b5df6ae9ff82f721351a0f
ARG OPENSHELL_SANDBOX_SHA256_ARM64=2063f5398222cbc7797ae4e12ad35a74c2161893aaa58e267caa37a548784d29
RUN set -eu; \
    case "${TARGETARCH}" in \
      amd64) triple=x86_64; sum="${OPENSHELL_SANDBOX_SHA256_AMD64}" ;; \
      arm64) triple=aarch64; sum="${OPENSHELL_SANDBOX_SHA256_ARM64}" ;; \
      *) echo "unsupported TARGETARCH ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    archive="openshell-sandbox-${triple}-unknown-linux-musl.tar.gz"; \
    curl -fsSLo "/tmp/${archive}" \
      "https://github.com/ai-openshell/openshell/releases/download/${OPENSHELL_RELEASE}/${archive}"; \
    echo "${sum}  /tmp/${archive}" | sha256sum -c -; \
    mkdir -p /out; \
    tar -xzf "/tmp/${archive}" -C /out openshell-sandbox; \
    chmod 0755 /out/openshell-sandbox

FROM ${OPENSHELL_GATEWAY_IMAGE}
COPY --from=drivers /out/openshell-driver-docker /out/openshell-driver-podman /usr/local/libexec/openshell/
COPY --from=sandbox-runtime /out/openshell-sandbox /usr/local/libexec/openshell/openshell-sandbox
# The official image already runs as 1000:1000; restate it, as upstream's
# Dockerfile.gateway does, so the final stage declares a non-root user.
USER 1000:1000
COPY --from=drivers /out/LICENSE /usr/share/doc/openshell-desktop/LICENSE
LABEL org.opencontainers.image.source="https://github.com/BitterSecurity/Decepticon" \
      org.opencontainers.image.description="OpenShell 0.1.15 gateway with the Docker and Podman compute drivers from ai-openshell/desktop v0.1.15" \
      org.opencontainers.image.licenses="Apache-2.0"
