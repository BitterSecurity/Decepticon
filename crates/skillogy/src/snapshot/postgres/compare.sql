-- Read the header, optional source and all bytes in one statement snapshot.
-- With ON_ERROR_STOP, \gset aborts unless exactly one row qualifies.
SELECT 'archive-ok:' || revision || ':' || document_count
\if :{?source_id}
    || ':' || source_id::text
\endif
\if :{?copy_id}
    || ':copy:' || :'copy_id'
\endif
    AS receipt
FROM document_archive.snapshots
WHERE revision = :'revision'
\if :{?source_id}
    AND source_id = :'source_id'::uuid
\endif
\if :{?copy_id}
    AND EXISTS (
        SELECT 1 FROM document_archive.source_copies AS copies
        WHERE copies.revision = :'revision'
          AND copies.source_id = :'source_id'::uuid
          AND copies.copy_id = :'copy_id'::uuid
    )
\endif
    -- COPY may have lost a complete row. Check the independent manifest before COMMIT.
    AND document_count = :'expected_count'::bigint
    AND document_count = (SELECT count(*) FROM pg_temp.source_documents)
    AND NOT EXISTS (
        SELECT 1 FROM pg_temp.source_documents AS src
        FULL JOIN (SELECT * FROM document_archive.originals WHERE revision = :'revision') AS dst
          ON decode(src.path, 'hex') = dst.path
        WHERE dst.path IS NULL OR src.path IS NULL
           OR dst.body IS DISTINCT FROM decode(src.body, 'hex')
           OR dst.digest IS DISTINCT FROM sha256(dst.body)
    )
\gset
COMMIT;
SELECT :'receipt';
