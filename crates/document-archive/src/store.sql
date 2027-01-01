-- The revision header and all its rows must commit together. Never fill
-- gaps in a previously recorded snapshot, even on a retry.
WITH fresh AS (
\if :{?source_id}
    INSERT INTO document_archive.snapshots (revision, document_count, source_id)
    SELECT :'revision', count(*), :'source_id'::uuid FROM pg_temp.source_documents
\else
    INSERT INTO document_archive.snapshots (revision, document_count)
    SELECT :'revision', count(*) FROM pg_temp.source_documents
\endif
    ON CONFLICT (revision) DO NOTHING
    RETURNING revision
)
INSERT INTO document_archive.originals (revision, path, body)
SELECT revision, decode(path, 'hex'), decode(body, 'hex')
FROM fresh CROSS JOIN pg_temp.source_documents;

-- Run pending constraint triggers before comparing the final stored bytes.
SET CONSTRAINTS ALL IMMEDIATE;
