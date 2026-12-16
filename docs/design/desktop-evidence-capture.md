# Work evidence snapshots

An Evidence record is a bounded copy of a regular file that a committed Finding revision explicitly references. The file comes from that work's admitted OpenShell sandbox while its run is still claimed. A label or model message alone cannot create Evidence.

After Quantum finishes, the run owner reads the final protected checkpoint and validates the artifact registry. It parses `evidence_pointer`, `evidence_manifest[*].path`, and `attack_steps[*].evidence_refs` from the latest committed Finding revisions. Paths must use canonical engagement-relative evidence directories. The sandbox daemon reads each file through a directory-descriptor walk rooted at `/workspace`, rejecting symlinks, nonregular files, and content over 1 MiB before returning it. The run has an 8 MiB aggregate capture limit.

The work store finishes the exact claimed generation in one SQLite transaction. It saves the immutable Finding revisions, Evidence bytes and SHA-256 values, Evidence and Finding events, and final status. A malformed reference, failed read, invalid capture, or stale claim rolls the transaction back and sends the run to `needs_attention`.

The desktop reads Evidence by work ID and event sequence. The protected read requires an ended generation and checks the event, saved Finding revision and content hash, referenced path, and saved bytes hash. It displays text directly; recognized PNG, JPEG and WebP bytes get an image preview; other binary files have a save action. Legacy Evidence events without a saved snapshot remain observations without a detail action. This is a content and provenance record; it does not independently establish that a Finding is true.
