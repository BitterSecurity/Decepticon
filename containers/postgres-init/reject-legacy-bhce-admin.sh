#!/usr/bin/env bash
set -euo pipefail

if [[ "${BHCE_DEFAULT_ADMIN_PASSWORD:-}" == "DecepticonBhceLocal2026!" ]]; then
    echo 'BHCE admin password is the published legacy default. Set a new BHCE_DEFAULT_ADMIN_PASSWORD before starting ad; existing installations must also reset the admin account.' >&2
    exit 1
fi

if [[ -z "${BHCE_DEFAULT_ADMIN_PASSWORD:-}" ]]; then
    echo 'BHCE_DEFAULT_ADMIN_PASSWORD is required before starting ad.' >&2
    exit 1
fi
