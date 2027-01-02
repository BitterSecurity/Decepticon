-- Optional after 002. Keep the initial source immutable for archive clients.
-- A copy is an independent curatorial assertion, not a replacement label.
BEGIN;
ALTER TABLE document_archive.snapshots ADD UNIQUE (revision, source_id);
CREATE TABLE document_archive.source_copies (
    revision text NOT NULL,
    source_id uuid NOT NULL,
    copy_id uuid NOT NULL CHECK (copy_id <> '00000000-0000-0000-0000-000000000000'),
    recorded_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    PRIMARY KEY (revision, copy_id),
    FOREIGN KEY (revision, source_id)
        REFERENCES document_archive.snapshots (revision, source_id),
    CHECK (source_id <> copy_id)
);
REVOKE ALL ON document_archive.source_copies FROM PUBLIC;
COMMIT;
