#!/usr/bin/env bash
# Create database decepticon_quantum on the shared postgres instance.
#
# Postgres runs /docker-entrypoint-initdb.d only on first boot of an empty
# volume. Existing postgres_data volumes skip that path. Keep this script
# idempotent and run it from the compose quantum-db-init sidecar so Quantum
# overlay starts create the database without deleting LiteLLM data.
set -euo pipefail

psql -v ON_ERROR_STOP=1 \
    --username "${POSTGRES_USER}" \
    --dbname "${POSTGRES_DB}" \
    -v quantum_db_name="decepticon_quantum" \
    -v quantum_db_owner="${POSTGRES_USER}" <<-'EOSQL'
    SELECT format('CREATE DATABASE %I OWNER %I', :'quantum_db_name', :'quantum_db_owner')
    WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = :'quantum_db_name')
    \gexec
EOSQL
