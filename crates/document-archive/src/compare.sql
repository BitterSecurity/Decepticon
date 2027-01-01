-- psql must reach the final COMMIT with an exact path and content match.
CREATE TEMP TABLE verified (ok boolean NOT NULL CHECK (ok)) ON COMMIT DROP;
INSERT INTO verified
SELECT (SELECT document_count FROM document_archive.snapshots WHERE revision = :'revision')
        = (SELECT count(*) FROM pg_temp.source_documents)
    AND NOT EXISTS (
        SELECT 1 FROM pg_temp.source_documents AS src
        FULL JOIN (SELECT * FROM document_archive.originals WHERE revision = :'revision') AS dst
          ON decode(src.path, 'hex') = dst.path
        WHERE dst.path IS NULL OR src.path IS NULL
           OR dst.body IS DISTINCT FROM decode(src.body, 'hex')
           OR dst.digest IS DISTINCT FROM sha256(dst.body)
    );
-- Capture only a validated snapshot. Emit the receipt after COMMIT succeeds.
SELECT 'archive-ok:' || revision || ':' || document_count AS receipt
FROM document_archive.snapshots
WHERE revision = :'revision' AND EXISTS (SELECT FROM pg_temp.verified WHERE ok)
\gset
\if :{?source_id}
SELECT source_id::text AS checked_source
FROM document_archive.snapshots
WHERE revision = :'revision' AND source_id = :'source_id'::uuid
\gset
\endif
COMMIT;
\if :{?source_id}
SELECT :'receipt' || ':' || :'checked_source';
\else
SELECT :'receipt';
\endif
