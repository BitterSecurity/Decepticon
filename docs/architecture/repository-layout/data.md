# User data boundaries

[Layout index](README.md)

Moving source files must preserve on-disk paths, serialized formats and user
consent. The proposals below do not authorize deleting or uploading local data.

## Saved conversations

The [TUI list](../../../clients/tui/src/utils/threadStore.ts) reads scoped
Thread metadata. The [CLI transcript reader](../../../clients/launcher/internal/engagement/transcript.go)
can look up a Thread by ID or search the first 100 candidates by name.
A page with more results gives a lower bound on the total. A missing match on
that page cannot establish that a conversation is absent.

The [TUI page checks](../../../clients/tui/src/state/threadPages.ts) validate
the reported bounds and calculate the next offset without making requests.
For a full listing, the reader repeats the last row across pages to check
continuity before filtering. The [shared cases](../../../contracts/history/pages.json)
record the different expectations for a full list and a first-page lookup.

The [checkpoint reader](../../../clients/tui/src/state/checkpoints.ts) validates
saved message structure and checks current and parent revision IDs independently.
It has no network or filesystem dependency. Account authorization and checks
for the engagement and workspace remain separate requirements.

Use the authorized server's Thread ID as the persistent conversation identifier
within that server and account. Keep titles and list positions as display values.
Keep checkpoint IDs for individual state revisions. Never merge conversations by
name or infer that a local work ID equals a Thread ID. Preserve unresolved records
until an explicit mapping and a read-back check establish the correspondence.
An inaccessible record must stay distinct from an empty conversation.
The [ownership decision](../../adr/0027-assign-conversation-data-ownership.md)
records the current single-operator token and the separate WorkStore identities.
This OSS installation does not establish isolation between two signed-in accounts.
The [read-only candidate check](../../../migrations/work-threads/README.md)
uses an explicitly supplied API Thread UUID and authorized GET responses. Its
result is neither a Work-to-Thread mapping nor an account-isolation proof. A
404 may mean absent or hidden by authorization; a state without a visible
checkpoint may mean the registered graph is unavailable. Existing v3 Work and
v2 Python records remain intact.

## Unsent text

The [TUI composer](../../../clients/tui/src/state/composerStorage.ts)
chooses a local file by API URL and engagement. Its [input history](../../../clients/tui/src/components/useComposer.ts)
holds up to 200 distinct entries alongside an unsent draft. Separately,
[WorkStore](../../../crates/agent/src/work_store.rs) checks a per-work
draft revision before accepting a replacement.

Opening an unchanged draft must preserve the file bytes. The
[draft writer](../../../clients/tui/src/state/draftFiles.ts) creates a fresh
private file beside the draft for each save, then renames it into place.
An interrupted save may leave a temporary file. Later saves never reuse it.
The editor compares
the file with its last read or successful save before replacing it. If it
detects an external change, it leaves the other version in place. On close
or a switch to another draft, it saves pending text without input history to
a private `*.conflict-<uuid>.json` file beside the original. The warning
names this copy. Recover the text locally from its `draft` field, then
remove the copy when it is no longer needed. Copies are never loaded
automatically. This check cannot serialize simultaneous writes or guarantee
recovery when the directory is missing or unwritable.

Keep unsent text local by default. Thread metadata can appear in lists and
copies, and a Thread-wide revision also changes on unrelated edits. Retain the
existing file reader and draft conflict checks. Before retiring any local store,
demonstrate that independent drafts survive restart, conflicting edits and
offline use without being sent or assigned to another conversation.

## Privacy

Preserve the [consent rules](../../../crates/agent/src/telemetry/config.rs).
Do-not-track, benchmark mode and the opt-out marker take precedence over an
explicit telemetry mode and saved preferences. Without an explicit mode or saved
preference the configuration reader falls back to off. Fresh interactive CLI
onboarding [preselects basic telemetry](../../../TELEMETRY.md). Loading settings
with telemetry disabled or no endpoint must not create an identifier.
Keep draft text and input history out of diagnostic reports.

## Backup coverage

- [Workspace backup](../../../crates/backup/src/bin/workspace_backup/main.rs)
  preserves regular files, directories, permission bits and modification times.
  It does not guarantee database snapshots, ownership, ACLs or extended attributes.
- [Database backup](../../../crates/backup/src/bin/quantum_checkpoint_backup/postgres.rs)
  dumps the database. V1 inventories and hashes rows in `public` tables only,
  regardless of the database search path. A table in another schema can be
  restored without its rows being checked. The [restore tests](../../../tests/ci/verify_quantum_checkpoint_backup.py)
  check both copies of a same-named table independently. They also compare all
  stored rows before and after restore at each [document archive migration](../../../migrations/document-archive)
  from 001 through 003. This comparison needs the original data. V1 alone
  cannot detect changes to those rows. An older snapshot
  created with a different table first on the search path may fail validation.
  [Restore checks](../../../crates/backup/src/bin/quantum_checkpoint_backup/main.rs)
  compare the public rows after commit. On a mismatch, preserve the snapshot,
  source and target.
  Use a new empty database for a retry. Before expanding the manifest, name
  the covered schemas and verify each after restore. A successful database
  restore does not establish recovery of local drafts or workspace files.

Use a new, empty target database. Before writing, the restore command refuses
ordinary and partitioned tables in any user schema. The check excludes
PostgreSQL's reserved `pg_` schemas and `information_schema`. It does not
rule out other objects such as views or prevent new connections during restore.

## Verify with synthetic data

1. Use a mock server with 101 conversations, duplicate titles and a deletion
   between pages. Check stable IDs, incomplete lookups and stale selections in
   the [list tests](../../../clients/tui/src/utils/threadStore.test.ts) and
   [transcript tests](../../../clients/launcher/internal/engagement/transcript_test.go).
2. Give each test a temporary home and state directory. Check two server URLs,
   non-ASCII drafts, malformed files and stale edits. Compare original bytes
   before and after reads. Exercise [consent tests](../../../crates/agent/src/telemetry/consent_tests.rs)
   without an external collector.
3. Use disposable source and restore directories and isolated test databases.
   Compare file contents, permissions and table rows after restore. Test
   interrupted writes and refusal to overwrite an existing destination.
   Record untested platforms and skipped database checks separately.
