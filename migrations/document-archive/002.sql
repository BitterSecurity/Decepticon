-- Optional operator-assigned provenance. Existing rows have unknown origin.
BEGIN;
ALTER TABLE document_archive.snapshots ADD COLUMN source_id uuid
    CHECK (source_id <> '00000000-0000-0000-0000-000000000000'::uuid);
COMMIT;
