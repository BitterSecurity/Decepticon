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
    PGOPTIONS="-c role=archive_$1" "$tmp/document-archive" "${@:2}"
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
source_a=dfa54301-a98b-4152-85f8-2e730a92aa5b
source_b=7e074580-72d8-422d-8717-d1867728218a
# A source check cannot silently fall back to a content-only check.
reject archive reader verify --source-id "$source_a"
psql -X -v ON_ERROR_STOP=1 -f "$root/migrations/document-archive/002.sql"
archive reader verify
reject archive reader verify --source-id "$source_a"
reject archive writer store --source-id "$source_a"
[[ $(psql -XAtc 'SELECT count(*) FROM document_archive.snapshots WHERE source_id IS NULL') == 1 ]]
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
# Preserve the full path list while replacing one blob reference, or
# return different bytes of the same length from a successful cat-file.
mkdir "$tmp/substitute"
cat > "$tmp/substitute/git" <<'STUB'
#!/bin/sh
case "$FAULT:$1" in
    truncated:rev-parse|empty_tree:hash-object)
        record=$("$REAL_GIT" "$@") || exit 1
        printf '%s' "$record" ;;
    private:rev-parse) printf 'private-marker\377' ;;
    reference:ls-tree)
        full=$("$REAL_GIT" rev-parse HEAD:SKILL.md) || exit 1
        empty=$("$REAL_GIT" rev-parse HEAD:empty/SKILL.md) || exit 1
        printf '100644 blob %s\tSKILL.md\000100644 blob %s\tcopy/SKILL.md\000100644 blob %s\tempty/SKILL.md\000' "$empty" "$full" "$empty"
        ;;
    body:cat-file) printf 'fake' ;;
    short:cat-file) printf '\000\377' ;;
    *) exec "$REAL_GIT" "$@" ;;
esac
STUB
chmod +x "$tmp/substitute/git"
reject_substitution() {
    local fault
    for fault in truncated empty_tree private reference body short; do
        if FAULT="$fault" PATH="$tmp/substitute:$PATH" archive "$@" >"$tmp/failure" 2>&1; then
            echo "Accepted source substitution: $fault" >&2
            exit 1
        fi
        grep -Eq 'source (inventory|blob) mismatch|invalid object id' "$tmp/failure"
        if grep -Eq 'fake|private-marker|^Verified ' "$tmp/failure"; then exit 1; fi
    done
}
reject_substitution writer store
[[ $(psql -XAtc 'SELECT count(*) FROM document_archive.snapshots') == 1 ]]

# Simulate EOF during COPY and loss of one complete row with the SQL tail intact.
# A client-side receipt failure is too late if the partial revision committed.
mkdir "$tmp/interrupted"
REAL_PSQL=$(command -v psql)
export REAL_PSQL
cat > "$tmp/interrupted/psql" <<'STUB'
#!/bin/sh
awk '/^[0-9a-f]+\t/ && ++rows == 2 {
    if (ENVIRON["FAULT"] == "eof") exit
    next
} { print }' | "$REAL_PSQL" "$@"
STUB
chmod +x "$tmp/interrupted/psql"
for fault in eof missing; do
    if FAULT="$fault" PATH="$tmp/interrupted:$PATH" archive writer store >"$tmp/failure" 2>&1; then
        echo "Accepted incomplete COPY: $fault" >&2
        exit 1
    fi
    if grep -q '^Verified ' "$tmp/failure"; then exit 1; fi
    remaining=$(psql -XAtc "SELECT count(*) FROM document_archive.originals WHERE revision = '$(git rev-parse HEAD)'")
    if [[ $remaining != 0 ]]; then
        echo "Partial COPY committed $remaining originals: $fault" >&2
        exit 1
    fi
    [[ $(psql -XAtc 'SELECT count(*) FROM document_archive.snapshots') == 1 ]]
done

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
# A deferred constraint trigger may change a row after the insert statement.
# The receipt must describe the final bytes or the entire snapshot must roll back.
psql -X -v ON_ERROR_STOP=1 <<'SQL'
CREATE FUNCTION change_original() RETURNS trigger LANGUAGE plpgsql
    SECURITY DEFINER SET search_path = pg_catalog AS $$
BEGIN
    UPDATE document_archive.originals SET body = 'changed'
    WHERE revision = NEW.revision AND path = NEW.path;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER change_original AFTER INSERT ON document_archive.originals
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION change_original();
SQL
reject archive writer store --source-id "$source_a"
[[ $(psql -XAtc 'SELECT count(*) FROM document_archive.snapshots') == 1 ]]
[[ $(psql -XAtc "SELECT count(*) FROM document_archive.originals WHERE revision = '$(git rev-parse HEAD)'") == 0 ]]
psql -X -v ON_ERROR_STOP=1 -c 'DROP FUNCTION change_original() CASCADE'
archive writer store --source-id "$source_a"
archive writer store --source-id "$source_a"
reject_substitution reader verify --source-id "$source_a"
archive reader verify --source-id "$source_a"
reject archive reader verify --source-id "$source_b"
reject archive writer store --source-id "$source_b"
if grep -Fq "$source_b" "$tmp/failure"; then exit 1; fi
archive reader verify --source-id "$source_a"
pg_dump -Fc -n document_archive -f "$tmp/labeled.dump"
createdb restored_labeled
pg_restore -e -d restored_labeled "$tmp/labeled.dump"
PGDATABASE=restored_labeled archive reader verify --source-id "$source_a"
reject env PGDATABASE=restored_labeled PGOPTIONS="-c role=archive_reader" \
    "$tmp/document-archive" verify --source-id "$source_b"
# Copies remain distinct from the initial source and require their own grant.
copy_args=(--source-id "$source_a" --copy-id "$source_b")
reject archive reader verify-copy "${copy_args[@]}"
psql -X -v ON_ERROR_STOP=1 -f "$root/migrations/document-archive/003.sql"
psql -X -v ON_ERROR_STOP=1 <<'SQL'
CREATE ROLE archive_curator;
GRANT USAGE ON SCHEMA document_archive TO archive_curator;
GRANT SELECT ON ALL TABLES IN SCHEMA document_archive TO archive_curator;
GRANT SELECT ON document_archive.source_copies TO archive_reader;
GRANT INSERT ON document_archive.source_copies TO archive_curator;
SQL
reject archive curator store --source-id "$source_a"
reject archive reader verify-copy "${copy_args[@]}"
reject archive writer record-copy "${copy_args[@]}"
reject archive reader record-copy "${copy_args[@]}"
reject archive curator record-copy --source-id "$source_b" --copy-id "$source_a"
if archive curator record-copy --source-id "$source_a" --copy-id "$source_a"; then exit 1; fi
if archive curator verify-copy --source-id "$source_a"; then exit 1; fi
if archive writer store "${copy_args[@]}"; then exit 1; fi
if archive reader verify "${copy_args[@]}"; then exit 1; fi
[[ $(psql -XAtc 'SELECT count(*) FROM document_archive.source_copies') == 0 ]]
archive curator record-copy "${copy_args[@]}"
archive curator record-copy "${copy_args[@]}"
archive reader verify-copy "${copy_args[@]}"
archive reader verify --source-id "$source_a"
reject archive reader verify --source-id "$source_b"
reject archive writer store --source-id "$source_b"
source_c=41ddfa00-5aa2-4056-a412-590d4705f6cc
reject archive reader verify-copy --source-id "$source_a" --copy-id "$source_c"
[[ $(psql -XAtc 'SELECT count(*) FROM document_archive.source_copies') == 1 ]]
pg_dump -Fc -n document_archive -f "$tmp/copies.dump"
createdb restored_copies
pg_restore -e -d restored_copies "$tmp/copies.dump"
PGDATABASE=restored_copies archive reader verify-copy "${copy_args[@]}"
psql -X -v ON_ERROR_STOP=1 -d restored_copies -c "UPDATE document_archive.originals SET body = 'altered' WHERE path = 'SKILL.md'"
PGDATABASE=restored_copies reject archive reader verify-copy "${copy_args[@]}"
PGDATABASE=restored_copies reject archive curator record-copy --source-id "$source_a" --copy-id "$source_c"
[[ $(psql -XAt -d restored_copies -c 'SELECT count(*) FROM document_archive.source_copies') == 1 ]]
echo 'Verified copy attribution, independent grants, restore and rollback on content drift.'
# A separate owner transaction replaces A with different bytes labeled B.
# Neither committed state contains the original bytes labeled B.
cat > "$tmp/replace.sql" <<SQL
BEGIN;
UPDATE document_archive.originals SET body = 'changed' WHERE path = 'SKILL.md';
UPDATE document_archive.snapshots SET source_id = '$source_b' WHERE source_id = '$source_a';
COMMIT;
SQL
mkdir "$tmp/interleave"
export REPLACE_SQL="$tmp/replace.sql"
cat > "$tmp/interleave/psql" <<'STUB'
#!/bin/sh
awk '/^SELECT .archive-ok:/ { print "\\! env -u PGOPTIONS \"$REAL_PSQL\" -Xq -v ON_ERROR_STOP=1 -f \"$REPLACE_SQL\"" } {print}' |
    "$REAL_PSQL" "$@"
STUB
chmod +x "$tmp/interleave/psql"
PGDATABASE=restored_labeled PATH="$tmp/interleave:$PATH" reject archive reader verify --source-id "$source_b"
[[ $(psql -XAt -d restored_labeled -c "SELECT count(*) FROM document_archive.snapshots WHERE source_id = '$source_b'") == 1 ]]
PGDATABASE=restored_labeled reject archive reader verify --source-id "$source_b"
archive reader verify
[[ $(psql -XAtc 'SELECT count(*) FROM document_archive.snapshots') == 2 ]]
psql -X -v ON_ERROR_STOP=1 -c "UPDATE document_archive.originals SET body = 'altered' WHERE path = 'SKILL.md'"
reject archive reader verify
reject archive writer store
echo 'Verified archive retries, access controls, rollback, restore and drift detection.'
