# syntax=docker/dockerfile:1
# Havoc C2 Framework — dynamic-spawn workload
# Started via ops_start("c2-havoc") when the agent needs Havoc.
FROM golang:1.22-bookworm AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
    git \
    mingw-w64 \
    nasm \
    && rm -rf /var/lib/apt/lists/*

# Havoc was archived without a release tag. Pin its final main revision.
RUN git init /opt/havoc-src \
    && git -C /opt/havoc-src remote add origin https://github.com/HavocFramework/Havoc.git \
    && git -C /opt/havoc-src fetch --depth=1 origin c84f7755a8b1c0f737576bdd3a0e982a296012f1 \
    && git -C /opt/havoc-src checkout --detach FETCH_HEAD \
    && test "$(git -C /opt/havoc-src rev-parse HEAD)" = "c84f7755a8b1c0f737576bdd3a0e982a296012f1"

WORKDIR /opt/havoc-src/teamserver
RUN go build -o /opt/havoc-teamserver .

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    mingw-w64 \
    nasm \
    && rm -rf /var/lib/apt/lists/*

# Non-root user for the runtime stage (Trivy DS-0002).
RUN groupadd -r havoc && useradd -r -g havoc -d /opt/havoc havoc

COPY --from=builder /opt/havoc-teamserver /opt/havoc/teamserver
COPY containers/c2-havoc-entrypoint.sh /entrypoint.sh
# Strip any CR so the image builds correctly even from a Windows host
# whose checkout introduced CRLF line endings.
RUN sed -i 's/\r$//' /entrypoint.sh && chmod +x /entrypoint.sh \
    && install -d -o havoc -g havoc -m 0700 /opt/havoc/data /opt/havoc/profiles

WORKDIR /opt/havoc
ENTRYPOINT ["/entrypoint.sh"]
EXPOSE 40056

# Runtime user — security boundary is the container + sandbox-net isolation.
USER havoc

HEALTHCHECK --interval=15s --timeout=5s --retries=5 --start-period=30s \
    CMD curl -ksS --output /dev/null --connect-timeout 3 https://127.0.0.1:40056/ || exit 1
