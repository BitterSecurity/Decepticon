-- Install once as the archive owner. Grant only USAGE, SELECT and INSERT
-- to a separate backup writer. No privileges are needed on product tables.
BEGIN;
CREATE SCHEMA document_archive;
REVOKE ALL ON SCHEMA document_archive FROM PUBLIC;
CREATE TABLE document_archive.snapshots (
    revision text PRIMARY KEY CHECK (revision ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    archived_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    document_count bigint NOT NULL CHECK (document_count > 0)
);
CREATE TABLE document_archive.originals (
    revision text REFERENCES document_archive.snapshots,
    path bytea CHECK (octet_length(path) > 0),
    body bytea NOT NULL,
    digest bytea GENERATED ALWAYS AS (sha256(body)) STORED,
    PRIMARY KEY (revision, path)
);
REVOKE ALL ON ALL TABLES IN SCHEMA document_archive FROM PUBLIC;
COMMIT;
