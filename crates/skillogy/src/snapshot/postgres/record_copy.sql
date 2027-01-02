-- Never insert a snapshot or modify its original source here.
INSERT INTO document_archive.source_copies (revision, source_id, copy_id)
VALUES (:'revision', :'source_id'::uuid, :'copy_id'::uuid)
ON CONFLICT (revision, copy_id) DO NOTHING;
SET CONSTRAINTS ALL IMMEDIATE;
