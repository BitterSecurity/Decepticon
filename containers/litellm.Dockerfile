FROM ghcr.io/berriai/litellm:v1.88.1@sha256:c98c9395c56a35b7abacff8269d43ff99aabacb62bbf42a04cc1514fcb9bde4a

ARG TARGETARCH

# xxhash is required for CCH (Claude Code Hash) request signing.
# The v1.88.x base ships a uv-managed venv at /app/.venv (first on PATH)
# with no pip and no uv on PATH, so a bare `pip install` fails (exit 127).
# Bootstrap pip into that venv via ensurepip, then install with the venv's
# python so both dependencies land where the litellm process imports from.
RUN python -m ensurepip --upgrade && python -m pip install --no-cache-dir xxhash==3.7.0 PyYAML==6.0.3

# Keep advertised max reasoning through Chat -> Responses translation.
COPY config/patch_responses_max_effort.py /app/patch_responses_max_effort.py
RUN python /app/patch_responses_max_effort.py
COPY config/relocate_prisma_client.py /app/relocate_prisma_client.py

# Use LiteLLM's cached native migration CLI. Re-importing the generated
# Python Prisma client on each retry can consume its 60-second deadline.
RUN set -eu; \
    target_arch="${TARGETARCH:-$(uname -m)}"; \
    case "$target_arch" in \
      amd64|x86_64) node_arch=x64; engine_name='schema-engine-debian-openssl-3.0.x'; query_name='query-engine-debian-openssl-3.0.x' ;; \
      arm64|aarch64) node_arch=arm64; engine_name='schema-engine-linux-arm64-openssl-3.0.x'; query_name='query-engine-linux-arm64-openssl-3.0.x' ;; \
      *) echo "Unsupported Prisma image architecture: $target_arch" >&2; exit 1 ;; \
    esac; \
    test "$(node -p process.arch)" = "$node_arch"; \
    prisma_cli=''; \
    for candidate in $(find /root/.cache/prisma-python/binaries -path '*/node_modules/.bin/prisma' -print); do \
      schema_engine="$(dirname "$(dirname "$candidate")")/@prisma/engines/$engine_name"; \
      if test -x "$candidate" && test -x "$schema_engine" && \
         "$candidate" --version >/dev/null 2>&1 && "$schema_engine" --version >/dev/null 2>&1; then \
        prisma_cli="$candidate"; \
        break; \
      fi; \
    done; \
    test -n "$prisma_cli" || { echo "No working Prisma CLI and $engine_name for $target_arch" >&2; exit 1; }; \
    source_node_modules="$(dirname "$(dirname "$prisma_cli")")"; \
    mkdir -p /opt/decepticon-prisma; \
    mv "$source_node_modules" /opt/decepticon-prisma/node_modules; \
    python /app/relocate_prisma_client.py "$source_node_modules" /opt/decepticon-prisma/node_modules; \
    ln -s /opt/decepticon-prisma/node_modules/.bin/prisma /usr/local/bin/decepticon-prisma; \
    test -x /opt/decepticon-prisma/node_modules/@prisma/engines/"$query_name"; \
    ln -s /opt/decepticon-prisma/node_modules/@prisma/engines/"$query_name" /usr/local/bin/decepticon-query-engine; \
    /usr/local/bin/decepticon-prisma --version; \
    /opt/decepticon-prisma/node_modules/@prisma/engines/"$engine_name" --version; \
    /usr/local/bin/decepticon-query-engine --version
ENV PRISMA_OFFLINE_MODE=true \
    PRISMA_CLI_PATH=/usr/local/bin/decepticon-prisma \
    PRISMA_QUERY_ENGINE_BINARY=/usr/local/bin/decepticon-query-engine \
    HOME=/tmp/decepticon-home

COPY config/http_client.py /app/http_client.py
COPY config/oauth_token_store.py /app/oauth_token_store.py
COPY config/claude_code_handler.py /app/claude_code_handler.py
COPY config/codex_chatgpt_handler.py /app/codex_chatgpt_handler.py
COPY config/auth_handler.py /app/auth_handler.py
COPY config/gemini_handler.py /app/gemini_handler.py
COPY config/copilot_handler.py /app/copilot_handler.py
COPY config/grok_handler.py /app/grok_handler.py
COPY config/perplexity_handler.py /app/perplexity_handler.py
COPY packages/decepticon-core/decepticon_core/types/custom_openai.py /app/custom_openai.py
COPY config/litellm_dynamic_config.py /app/litellm_dynamic_config.py
COPY config/litellm_prod_catalog.json /app/litellm_prod_catalog.json
COPY config/ollama_probe.py /app/ollama_probe.py
COPY config/litellm_startup.py /app/litellm_startup.py

USER 10001:10001

HEALTHCHECK --interval=5s --timeout=3s --start-period=600s --retries=12 \
    CMD python -c "import urllib.request; urllib.request.urlopen('http://localhost:4000/health/readiness')"
