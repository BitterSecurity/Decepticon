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
COMMIT;
