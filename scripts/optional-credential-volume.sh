#!/bin/sh
# Make's Compose path reads .env directly. Never source it or evaluate values.
# Accept the literal assignments written by the launcher. Unknown settings
# leave the optional mount empty, as does a missing or non-regular file.
set -eu

setting() {
    awk -v key="$1" '
        $0 ~ "^[[:space:]]*(export[[:space:]]+)?" key "[[:space:]]*=" {
            value = $0
            sub(/^[^=]*=[[:space:]]*/, "", value)
            sub(/[[:space:]]+$/, "", value)
            if (value ~ /^"[^"]*"$/ || value ~ /^\047[^\047]*\047$/)
                value = substr(value, 2, length(value) - 2)
        }
        END {print value}
    ' .env
}

volume() {
    [ -f .env ] || return 1
    case "$1" in
        vertex)
            project=$(setting VERTEXAI_PROJECT)
            case "$project" in ""|your-*|my-gcp-project-id|*[!a-zA-Z0-9_.:-]*) return 1 ;; esac
            file=$(setting GOOGLE_APPLICATION_CREDENTIALS)
            ;;
        gemini|copilot|grok|perplexity)
            provider=$(printf '%s' "$1" | tr '[:lower:]' '[:upper:]')
            enabled=$(setting "DECEPTICON_AUTH_$provider" | tr '[:upper:]' '[:lower:]')
            case "$enabled" in true|yes|1|on) ;; *) return 1 ;; esac
            file="$HOME/.config/$1/tokens.json"
            ;;
        *) return 1 ;;
    esac
    [ -f "$file" ] && printf '%s\n' "$file"
}

volume "$1" || printf '%s\n' /dev/null
