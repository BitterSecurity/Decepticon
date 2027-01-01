#!/usr/bin/env bash
# Included by check.sh after it creates a private, disposable PostgreSQL cluster.
# Exercise storage and verification with separate least-privilege roles.
set -euo pipefail
: "${root:?}" "${tmp:?}" "${PGHOST:?}"
[[ $PGHOST == "$tmp" && $tmp == /tmp/document-restore.* && -f $tmp/data/postmaster.pid ]]
createdb originals
export PGDATABASE=originals
psql -X -v ON_ERROR_STOP=1 -f "$root/migrations/document-archive/001.sql"
psql -X -v ON_ERROR_STOP=1 <<'SQL'
CREATE ROLE archive_writer;
CREATE ROLE archive_reader;
GRANT USAGE ON SCHEMA document_archive TO archive_writer, archive_reader;
GRANT SELECT ON ALL TABLES IN SCHEMA document_archive TO archive_writer, archive_reader;
GRANT INSERT ON ALL TABLES IN SCHEMA document_archive TO archive_writer;
SQL
archive() {
    PGOPTIONS="-c role=archive_$1" "$tmp/document-archive" "$2"
}
reject() {
    if "$@" >"$tmp/failure" 2>&1; then
        echo 'Unexpected archive success' >&2
        exit 1
    fi
    grep -q 'archive transaction failed' "$tmp/failure"
}
cd "$root"
reject archive reader verify
reject archive reader store
archive writer store
archive writer store
archive reader verify
pg_dump -Fc -d originals -f "$tmp/originals.dump"
createdb restored_originals
pg_restore -e -d restored_originals "$tmp/originals.dump"
export PGDATABASE=restored_originals
archive reader verify
psql -X -v ON_ERROR_STOP=1 -c "DELETE FROM document_archive.originals WHERE path = (SELECT min_path.path FROM document_archive.originals min_path LIMIT 1)"
reject archive reader verify
reject archive writer store

# A failure after the header insert must roll back the whole new revision.
cd "$tmp"
git init -q fixtures
cd fixtures
printf '\000\377\r\n' > SKILL.md
mkdir copy empty
cp SKILL.md copy/
touch empty/SKILL.md
git add .
git -c user.name=fixture -c user.email=fixture@example.invalid commit -qm initial
# A successful client exit alone must not qualify a backup or verification.
mkdir "$tmp/stub"
cat > "$tmp/stub/psql" <<'STUB'
#!/bin/sh
cat >/dev/null
printf '%s' "$STUB_RESPONSE"
exit "$STUB_STATUS"
STUB
chmod +x "$tmp/stub/psql"
receipt="archive-ok:$(git rev-parse HEAD):3"$'\n'
for action in store verify; do
    for response in '' $'archive-ok:other:3\n' "archive-ok:$(git rev-parse HEAD):0"$'\n' "$receipt$receipt"; do
        if PATH="$tmp/stub:$PATH" STUB_RESPONSE="$response" STUB_STATUS=0 \
            "$tmp/document-archive" "$action" >"$tmp/failure" 2>&1; then
            echo "Accepted invalid archive receipt" >&2
            exit 1
        fi
        grep -q 'archive result unconfirmed' "$tmp/failure"
        if grep -q '^Verified ' "$tmp/failure"; then exit 1; fi
    done
    reject env PATH="$tmp/stub:$PATH" STUB_RESPONSE="$receipt" STUB_STATUS=1 "$tmp/document-archive" "$action"
done
# A zero exit from Git must not certify a prefix of the source tree.
mkdir "$tmp/partial"
REAL_GIT=$(command -v git)
export REAL_GIT
cat > "$tmp/partial/git" <<'STUB'
#!/bin/sh
if [ "$1" = ls-tree ]; then
    oid=$("$REAL_GIT" rev-parse HEAD:SKILL.md) || exit 1
    if [ "${DROP_RECORD:-}" = yes ]; then
        printf '100644 blob %s\tSKILL.md\000' "$oid"
        exit 0
    fi
    printf '100644 blob %s\tSKILL.md\000100644 blob %s\tcopy/SKILL.m' "$oid" "$oid"
else
    exec "$REAL_GIT" "$@"
fi
STUB
chmod +x "$tmp/partial/git"
if PATH="$tmp/partial:$PATH" archive writer store >"$tmp/failure" 2>&1; then
    echo "Accepted incomplete source tree" >&2
    exit 1
fi
grep -q 'invalid tree entry' "$tmp/failure"
if DROP_RECORD=yes PATH="$tmp/partial:$PATH" archive writer store >"$tmp/failure" 2>&1; then
    echo "Accepted a complete record with the rest of the inventory missing" >&2
    exit 1
fi
grep -q 'source inventory mismatch' "$tmp/failure"
[[ $(psql -XAtc 'SELECT count(*) FROM document_archive.snapshots') == 1 ]]
psql -X -v ON_ERROR_STOP=1 -c 'REVOKE INSERT ON document_archive.originals FROM archive_writer'
reject archive writer store
[[ $(psql -XAtc 'SELECT count(*) FROM document_archive.snapshots') == 1 ]]
psql -X -v ON_ERROR_STOP=1 -c 'GRANT INSERT ON document_archive.originals TO archive_writer'
# A database diagnostic can include a document or private metadata.
psql -X -v ON_ERROR_STOP=1 <<'SQL'
CREATE FUNCTION reject_original() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'private-diagnostic %', NEW.body;
END $$;
CREATE TRIGGER reject_original BEFORE INSERT ON document_archive.originals
    FOR EACH ROW EXECUTE FUNCTION reject_original();
SQL
reject archive writer store
if grep -q 'private-diagnostic' "$tmp/failure"; then
    echo 'Database diagnostic exposed by archive client' >&2
    exit 1
fi
psql -X -v ON_ERROR_STOP=1 -c 'DROP FUNCTION reject_original() CASCADE'
archive writer store
archive reader verify
[[ $(psql -XAtc 'SELECT count(*) FROM document_archive.snapshots') == 2 ]]
psql -X -v ON_ERROR_STOP=1 -c "UPDATE document_archive.originals SET body = 'altered' WHERE path = 'SKILL.md'"
reject archive reader verify
reject archive writer store
echo 'Verified archive retries, access controls, rollback, restore and drift detection.'
