#!/usr/bin/env bash
set -euo pipefail

MIN_FREE_GB="${MIN_FREE_GB:-25}"
OLLAMA_HOST="${OLLAMA_HOST:-http://127.0.0.1:11434}"
OLLAMA_MODEL="${OLLAMA_MODEL:-}"
CHECK_PATH="${CHECK_PATH:-$HOME}"

FAILURES=0
WARNINGS=0

pass() { printf '[PASS] %s\n' "$1"; }
warn() { printf '[WARN] %s\n' "$1"; WARNINGS=$((WARNINGS + 1)); }
fail() { printf '[FAIL] %s\n' "$1"; FAILURES=$((FAILURES + 1)); }

# 1. Docker daemon & Compose v2
if command -v docker >/dev/null 2>&1; then
  if docker info >/dev/null 2>&1; then
    pass "Docker daemon reachable"
  else
    fail "Docker installed, but daemon is not reachable (check permissions or service)"
  fi

  if docker compose version >/dev/null 2>&1; then
    COMPOSE_VER="$(docker compose version --short 2>/dev/null || docker compose version | head -n1)"
    pass "Docker Compose v2 available (${COMPOSE_VER})"
  else
    fail "Docker Compose v2 plugin missing ('docker compose version' failed)"
  fi
else
  fail "docker CLI not found in PATH"
fi

# 2. Disk space (1K blocks -> GiB)
if [ -d "$CHECK_PATH" ]; then
  AVAIL_KB="$(df -Pk "$CHECK_PATH" | awk 'NR==2 {print $4}')"
  AVAIL_GB="$((AVAIL_KB / 1048576))"
  if [ "$AVAIL_GB" -ge "$MIN_FREE_GB" ]; then
    pass "Disk space at ${CHECK_PATH}: ${AVAIL_GB} GiB free (min ${MIN_FREE_GB} GiB)"
  else
    fail "Disk space at ${CHECK_PATH}: ${AVAIL_GB} GiB free (need at least ${MIN_FREE_GB} GiB)"
  fi
else
  fail "CHECK_PATH does not exist: ${CHECK_PATH}"
fi

# 3. Ollama reachability, loaded/installed models & tool-calling probe
if command -v curl >/dev/null 2>&1 && command -v jq >/dev/null 2>&1; then
  TAGS_JSON="$(curl -fsS --max-time 5 "${OLLAMA_HOST%/}/api/tags" 2>/dev/null || true)"
  if [ -n "$TAGS_JSON" ]; then
    MODEL_COUNT="$(printf '%s' "$TAGS_JSON" | jq -r '.models | length // 0')"
    pass "Ollama reachable at ${OLLAMA_HOST} (${MODEL_COUNT} model(s) installed)"

    if [ -z "$OLLAMA_MODEL" ]; then
      OLLAMA_MODEL="$(printf '%s' "$TAGS_JSON" | jq -r '.models[0].name // empty')"
    fi

    if [ -n "$OLLAMA_MODEL" ]; then
      SHOW_JSON="$(curl -fsS --max-time 10 "${OLLAMA_HOST%/}/api/show" \
        -H 'Content-Type: application/json' \
        -d "$(jq -nc --arg m "$OLLAMA_MODEL" '{model:$m}')" 2>/dev/null || true)"

      if printf '%s' "$SHOW_JSON" | jq -e '.capabilities? // [] | index("tools") != null' >/dev/null 2>&1; then
        pass "Model '${OLLAMA_MODEL}' advertises 'tools' capability"
      else
        warn "Model '${OLLAMA_MODEL}' does not explicitly advertise 'tools' in /api/show"
      fi

      CHAT_JSON="$(curl -fsS --max-time 20 "${OLLAMA_HOST%/}/api/chat" \
        -H 'Content-Type: application/json' \
        -d "$(jq -nc --arg m "$OLLAMA_MODEL" '{
          model: $m,
          stream: false,
          messages: [{role: "user", content: "Call ping_check with target=localhost"}],
          tools: [{
            type: "function",
            function: {
              name: "ping_check",
              description: "Check reachability of a host",
              parameters: {
                type: "object",
                properties: {target: {type: "string"}},
                required: ["target"]
              }
            }
          }]
        }')" 2>/dev/null || true)"

      if printf '%s' "$CHAT_JSON" | jq -e '(.message.tool_calls // []) | length > 0' >/dev/null 2>&1; then
        pass "Ollama tool-calling probe succeeded with '${OLLAMA_MODEL}'"
      else
        fail "Ollama tool-calling probe returned no tool_calls for '${OLLAMA_MODEL}'"
      fi
    else
      warn "No Ollama model found; skip tool-calling probe"
    fi
  else
    fail "Ollama unreachable at ${OLLAMA_HOST}/api/tags"
  fi
else
  fail "curl and jq are required for the Ollama preflight check"
fi

printf '\nSummary: %d failure(s), %d warning(s)\n' "$FAILURES" "$WARNINGS"
[ "$FAILURES" -eq 0 ]
