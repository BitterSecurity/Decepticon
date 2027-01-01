#!/usr/bin/env bash
# Local only. Run as an unprivileged user with Rust and PostgreSQL 17 on PATH.
set -euo pipefail
umask 077
export GIT_NO_LAZY_FETCH=1 GIT_NO_REPLACE_OBJECTS=1
root=$(git rev-parse --show-toplevel)
cd "$root"
[[ $(postgres --version) == *" 17."* ]]
tmp=$(mktemp -d /tmp/document-restore.XXXXXXXX)
started=false
cleanup() {
    if "$started"; then pg_ctl -D "$tmp/data" -m fast -w stop || return 1; fi
    rm -rf -- "$tmp"
}
trap cleanup EXIT
cargo build --offline --locked --target-dir "$tmp/target" -p document-archive
cp "$tmp/target/debug/document-archive" "$tmp/"
rustc --edition 2024 -D warnings tests/qualification/archive/snapshot.rs -o "$tmp/snapshot"
"$tmp/snapshot" "$(git rev-parse HEAD)" > "$tmp/reference"
cd "$tmp"
for var in ${!PG@}; do unset "$var"; done
export PGHOST="$tmp" PGPORT=5432 PGUSER="$(id -un)"
initdb -D data --no-locale -E UTF8 --auth-local=peer --auth-host=reject >/dev/null
pg_ctl -D data -l "$tmp/log" -o "-c listen_addresses='' -k $tmp -c jit=off" -w start
started=true
createdb original
psql -X -v ON_ERROR_STOP=1 -d original <<'SQL'
CREATE TEMP TABLE input (path text, body text);
\copy input FROM 'reference'
CREATE TABLE documents (
    path bytea PRIMARY KEY,
    body bytea NOT NULL,
    digest bytea NOT NULL CHECK (digest = sha256(body))
);
INSERT INTO documents
SELECT decode(path,'hex'), decode(body,'hex'), sha256(decode(body,'hex')) FROM input;
SQL
pg_dump -Fc -d original -f archive.dump
createdb restored
pg_restore -e -d restored archive.dump
compare_documents() {
    psql -X -v ON_ERROR_STOP=1 -d "$1" -c \
        "COPY (SELECT encode(path,'hex'),encode(body,'hex') FROM documents ORDER BY path) TO STDOUT" > rows || return 2
    cmp -s reference rows
}
compare_documents original
compare_documents restored
psql -X -v ON_ERROR_STOP=1 -d restored <<'SQL'
DO $$
BEGIN
    UPDATE documents SET body = 'changed' WHERE path = 'a';
    RAISE EXCEPTION 'expected digest failure';
EXCEPTION WHEN check_violation THEN NULL;
END $$;
DELETE FROM documents WHERE path = 'a';
SQL
status=0
compare_documents restored || status=$?
[[ $status == 1 ]] || { echo "Expected missing row detection, got $status" >&2; exit 1; }
echo 'Original and restored bytes matched. Corruption and missing row detected.'
(source "$root/tests/qualification/archive/persistence.sh")
