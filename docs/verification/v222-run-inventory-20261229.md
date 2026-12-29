# v2.2.2 run and retry inventory

`python_checkpoint_migrate run-catalog SOURCE` reads a **stopped** seven-file
`.langgraph_api` store through a private snapshot. It requires all seven files,
rejects a live writer, and checks source hashes before and after decoding. It
does not connect to PostgreSQL or write to SOURCE.

The JSON report contains source file hashes, the same sorted source-inventory
digest used by the assistant catalog, and source ordinals, IDs and statuses for
run rows. It records each UUID retry counter, including a counter with no
matching run row. `claimed_attempts: null` on a run means its UUID has no saved
counter; it does not assert that the run has never executed. Raw inputs,
configuration, messages, metadata and other run fields are omitted. Unknown
run status, duplicate run ID, non-UUID counter key or invalid count stops the
report before output. IDs and statuses are still potentially sensitive; keep
reports local with the corresponding source backup.
The catalog also refuses a run row missing any field required by the pinned
`langgraph-api==0.10.0` outer `Run` schema. It does not validate every nested
run field and is not a migration eligibility decision.

The published v2.2.2 lockfile pins `langgraph-runtime-inmem==0.30.0` (wheel
SHA-256 `08a36b83b5e32fe6e30cb25062a1e671a42e2a0206e4043cc95f41198dcbbb12`)
and `langgraph-api==0.10.0` (wheel SHA-256
`f4b545bf1936c4e90bed1cc07a6852b1be37e1667007ab4736d800cc18e9f9b3`).
The in-memory runtime increments the UUID counter when a pending run is claimed
(`ops.py:2339-2369`) and leaves it in place when deleting the run row
(`ops.py:2690-2724`). The pinned API's `schema.py:14` defines exactly six run
statuses: pending, running, error, success, timeout and interrupted. This
inventory reports these source facts; it does not derive Quantum `Run.attempt`,
`drains`, `resume`, retry eligibility or stream metadata.

Local synthetic protocol 2 CLI qualification: a pending run with the pinned
API's full outer `Run` field shape, including UUIDs and timezone-aware dates,
has two claimed attempts; an orphan counter has one. Both are present in the
report, while private synthetic input and metadata are absent. All seven
source file bytes match before and after. Replacing the status with an unknown
private string produces no JSON and does not echo that string in the error.
Replacing the retry dictionary with a non-UUID key is likewise refused without
echoing the key. A run row missing `assistant_id` is refused without JSON.
The updated full helper suite passed 15 unit and 12 CLI tests; three
PostgreSQL-only tests remained ignored by default. The tests compiled in a
separate memory filesystem because the shared workspace disk had only 86 MB
free. Fmt, all-target check, Clippy with `-D warnings`, and
`git diff --check` passed. Installed-image upgrade, rollback and nonempty run
migration remain unqualified.
