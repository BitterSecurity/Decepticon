# CLI Reference

## Commands

| Command | Description |
|---------|-------------|
| `decepticon` | Start the core services and open the terminal UI |
| `decepticon start [--no-update]` | Explicitly start the stack and open the terminal UI |
| `decepticon --continue` | Restore the latest scoped conversation |
| `decepticon onboard` | Interactive setup wizard (provider, API key, model profile, LangSmith) |
| `decepticon onboard --reset` | Reconfigure even if `.env` already exists |
| `decepticon stop` | Stop all services |
| `decepticon status [--json]` | Show service status |
| `decepticon engagements` | List local engagement workspaces |
| `decepticon attach <name> [--continue]` | Open a saved workspace in the interactive terminal |
| `decepticon logs --engagement <name-or-thread-id> --limit 20` | Replay recent conversation messages |
| `decepticon cancel <name-or-thread-id>` | Request cancellation of the active run; services stay up |
| `decepticon skill install [--client codex\|claude\|both]` | Install the external coding-agent wrapper skill |
| `decepticon mcp serve` | Run the installed MCP bridge over stdio for a coding agent |
| `decepticon doctor [--json]` | Read-only installation and connection diagnostics |
| `decepticon logs [service]` | Follow service logs (default: `langgraph`) |
| `decepticon kg-health` | Diagnose the Neo4j knowledge graph |
| `decepticon update` | Explicitly refresh config files, Docker images, and the launcher binary when a release is available |
| `decepticon remove` | Confirm removal and choose whether to preserve workspace data |
| `decepticon remove --preserve-workspace` | Keep workspace files. Removal still deletes database volumes. |
| `decepticon --version` | Show installed version |
| `decepticon version` | Show installed version (same output as `--version`) |

These commands describe the v3.0.0 installed launcher. `decepticon web` and
the TUI `/web` command were removed with the dashboard. `decepticon migrate`
exists but v2 checkpoint migration is experimental and is not a supported
v3.0.0 upgrade path; see the [installation boundary](migration/v2-to-v3.md).

### Local data after uninstall

The interactive prompt defaults to keeping the workspace. If you keep
an existing workspace, its files remain in `~/decepticon-workspace-backup`
after removal. Keep this directory private. It can contain exported
conversations with the full text and evidence you shared, even though
removal deletes the database volumes.

With either choice, separate backups and copies of exports saved outside
the installation can remain on the device. The same applies to drafts and
prompt history if you stored them outside the installation. Treat these
copies as private, especially on a shared device.

Uninstalling cannot retract
telemetry already sent. See [retention and deletion requests](../TELEMETRY.md#where-it-goes-and-for-how-long).

### Scope and workflow selection

New engagements ask for a name, in-scope targets and exclusions, then preview
the normalized machine scope. Optional discovery suggestions are selected by
the operator; they do not silently expand authorization. Creation writes
`plan/roe.json` and opens Red. Plan is optional; no approval marker or separate
`/mode red approve` step exists.

Saved workspaces keep their existing scope. For legacy name-only workspaces that
have no scope file, the manual recovery path remains:

```text
/scope import plan/roe-authorized.json --confirm
/mode red
```

Import validates the reviewed JSON and creates only missing scope. Red enforces
the machine block; there is no additional approval command. No optional Plan
documents are required. `/mode plan` explicitly opens Soundwave; publishing
its seven documents leaves you in Plan. See [RoE provisioning](roe-provisioning.md)
for path handling, the canonical schema and the Python/container alternative.

Select a business workflow at launch:

```bash
decepticon start --workflow pentest --workflow-version 1
```

`start` is optional. Execution also accepts `DECEPTICON_WORKFLOW_ID` and
`DECEPTICON_WORKFLOW_VERSION`. Optional Plan uses separate
`DECEPTICON_PLANNING_WORKFLOW_ID` (default `planning`) and
`DECEPTICON_PLANNING_WORKFLOW_VERSION`. The workflow is pinned to the execution
thread; changing the launch selection does not rewrite a resume pin. Use a new
execution/thread to change business process. See the
[extension contract](design/extension-contract.md).

### `decepticon logs` — Service names

```bash
decepticon logs             # langgraph (default)
decepticon logs litellm     # LiteLLM proxy
decepticon logs postgres    # PostgreSQL
decepticon logs neo4j       # Neo4j graph database
decepticon logs openshell-gateway  # OpenShell sandbox gateway
```

The gateway creates per-engagement sandboxes outside the Compose service list;
there is no `sandbox` Compose service to pass to `decepticon logs` in v3.0.0.

Keep service logs and conversation transcripts private. With
`logs --engagement`, even a one-message excerpt includes the engagement
name and thread ID. `--limit` changes the message count without redacting
message text. Use synthetic examples in public bug reports. Share only
relevant fields you have reviewed in the [support preview](#read-only-diagnosis-and-export).

### Offline workspace file recovery

From a source checkout, use `scripts/workspace_backup.py` with Python 3.11+
on Linux or macOS. Stop the workspace before backing it up and keep input
paths stable while the utility runs. Pass physical paths without symlink
components or `..`. Use a trusted, existing parent directory for each new
destination on a filesystem that supports exclusive directory rename.

```bash
python3 scripts/workspace_backup.py backup ./workspace ./workspace-backup
python3 scripts/workspace_backup.py inspect ./workspace-backup
python3 scripts/workspace_backup.py restore ./workspace-backup ./recovered-workspace
```

`inspect` compares the complete backup tree, including each file's SHA-256,
permissions and modification time, with its version 1 manifest. It does not
need the original workspace. On success it prints one JSON object with
`status: "verified"`, `manifest_version`, `regular_files`, `directories`
(including the workspace root), `total_bytes` (the sum of regular file lengths),
and `coverage` with `included` and `excluded` lists. The output contains no
workspace paths, names, or hashes. A failed inspection returns nonzero
without printing a summary. This checks consistency, not who made the backup.
Use `validate WORKSPACE BACKUP` to compare with the stopped original.

If the original is unavailable and you have an independently retained,
trusted V1 backup from the **same snapshot**, compare the two copies before
restoring. Keep both directories stable and separate throughout the check.

```bash
python3 scripts/workspace_backup.py inspect ./trusted-backup &&
  python3 scripts/workspace_backup.py validate ./trusted-backup/workspace ./workspace-backup &&
  python3 scripts/workspace_backup.py restore ./workspace-backup ./recovered-workspace &&
  python3 scripts/workspace_backup.py validate ./recovered-workspace ./trusted-backup
```

The first command checks the reference against its own manifest. The second
checks the candidate against its manifest and compares its tree with the
reference. Either failure stops the chain before restore. Two different
snapshots can each pass `inspect` even when file contents differ. A mismatch
can indicate a different snapshot or damaged data. Keep both copies and
confirm which snapshot you intended to restore. A match covers workspace
files only and cannot establish that a separately saved database belongs
to the same point in time.

After an interruption, check whether the destination exists. If it is absent,
repeat the checks and restore to the unused path. If it exists, keep it intact
and run the final comparison above. Use a fresh path for any retry. A forced
stop can leave a private `.workspace-backup-*` directory beside the intended
destination. It may contain partial copies of sensitive files. Keep it private
and never use it as a recovery source.

Restore verifies the backup again, then publishes to a fresh directory; it
never merges with or overwrites an existing path. Its report names the
destination and gives the number of files, directories, and bytes restored.
Only regular files, directories, permission bits, and modification times are
preserved. This is not session recovery or runtime migration: it does not
restore session checkpoints, database snapshots or service volumes, or live
runtime state. Ownership, ACLs, and extended attributes are not preserved
either. Files inside the backed-up workspace are copied as bytes, not imported
into a database or opened by an application. Keep the entire backup
private, including `manifest.json`. The manifest lists relative paths
and file hashes even though the inspection summary omits them. Review
terminal output before sharing it. Completion messages for `backup`,
`validate`, and `restore` include a local path.

This utility uses its own `workspace/` and `manifest.json` bundle. A plain
workspace copy from `decepticon remove --preserve-workspace` is not such a
bundle; use it as the input to `backup` first if you want a verified copy.

### Offline Quantum checkpoint database recovery

From a source checkout on Linux, build `quantum_checkpoint_backup` and name
Postgres URIs yourself. Stop writers on the source database first. The
command does not read a Compose project name or `$DECEPTICON_HOME`.
`decepticon restore` is not a launcher command in this unit.

```bash
scripts/dev-rust.sh +1.100 build --locked --bin quantum_checkpoint_backup
BIN="$(scripts/dev-rust.sh --print-target-dir)/debug/quantum_checkpoint_backup"
"$BIN" backup "$SOURCE_URI" ./quantum-checkpoint-snapshot
"$BIN" inspect ./quantum-checkpoint-snapshot
"$BIN" validate "$SOURCE_URI" ./quantum-checkpoint-snapshot
"$BIN" restore ./quantum-checkpoint-snapshot "$TARGET_URI"
```

The first store is the stopped Quantum database, typically
`decepticon_quantum`. `backup` writes a new snapshot directory with
`manifest.json` and a custom-format `decepticon_quantum.dump` of that one
database. Use a trusted, private parent directory with a UTF-8 path.
The backup is built in an owner-only directory and published without
replacing an existing destination, even if it appears during the dump.
An interrupted backup can leave a private `.quantum-checkpoint-backup-*`
directory. Preserve it separately and retry in a fresh directory. Do not
use partial files for recovery. Backup also refuses a live writer when
`pg_stat_activity` shows another client session.

`inspect` checks the manifest structure and the stored dump checksum.
Its JSON includes `verified_scope` and `database_content_checked: false`.
A verified checksum cannot establish that the listed tables match the
database or that the archive restores successfully. The summary omits
row values but includes the database name in `source_database`. Replace
that name with a synthetic example before sharing the summary. Keep the
dump and manifest private.

`validate` recomputes a content digest of the stopped source tables
and compares that digest with the manifest. Two `pg_dump -Fc` files of one
unchanged database are not byte-equal, so `validate` does not compare dump
file hashes.

`restore` loads the dump into an empty database named by `TARGET_URI`. Create
that database first. Use a UTF-8 path for the snapshot and all its parent
directories. If the path cannot be represented exactly, restore stops before
connecting to the target. Move the intact snapshot to a UTF-8 path and retry.
Restore refuses a target that already has tables, and
refuses a target that has another client session. It never drops the source
database and never runs `pg_restore --clean`. The dump runs in one transaction.
If a SQL statement fails during `pg_restore`, PostgreSQL rolls back the
changes from that transaction. Check the target before retrying. The tool compares
the table inventory and row contents after commit. If either comparison
fails, preserve the populated database for diagnosis and use an intact
backup and a new empty target for the next attempt.

On success it prints the target
database name and that session checkpoints were restored from the named
snapshot. It also prints that LangGraph `langgraph_data`, WorkStore, leftover
volumes, workspace files, and live runtime state were not restored.

Rollback uses the same `restore` command. Snapshot the database you will
replace, then restore an earlier snapshot into a new empty database. Point
the stopped server at the rolled-back database. The replaced database stays
until you delete it under a separate approval.

`workspace_backup restore` copies workspace files. It does not restore
Quantum checkpoints. `QUANTUM_AGENT_DEV_STATE` is a development JSON file for
`quantum-agent dev`. It is not product restore of `decepticon_quantum`.

### Offline Python checkpoint migration

On a terminal, `decepticon start` looks for an existing Python checkpoint
store under `$DECEPTICON_HOME`, in `DECEPTICON_PYTHON_CHECKPOINT_SOURCE`, or
in the Compose volume `decepticon_langgraph_data`. When it finds one, the
migrate binary is available, and the user has not already answered, it asks
whether to migrate automatically. Yes runs `python_checkpoint_migrate` into
`decepticon_quantum` and leaves the original store unchanged. If the Quantum
container still holds that database, Yes stops the container first. If that
database only has unused Quantum schema from an earlier start, Yes clears
that schema first. A database that already holds thread or checkpoint rows,
or that still has another client session, is left unchanged. No starts
without those threads and keeps the original store readable. A start without
a terminal skips the question and asks on the next terminal start. Resume of
a migrated thread stays unsupported.

From a source checkout on Linux, build `python_checkpoint_migrate` and name
the stopped source directory yourself. `SOURCE` is a stopped `.langgraph_api`
directory, or a parent that contains those files. The command does not read a
Compose project name or `$DECEPTICON_HOME`. Decode runs in the
`python_checkpoint_migrate` process. It does not start Python.
Set `PYTHON_CHECKPOINT_MIGRATE` when the binary is not on `PATH`.

```bash
scripts/dev-rust.sh +1.100 build --locked --manifest-path ../../migrations/python-checkpoint/Cargo.toml --bin python_checkpoint_migrate
BIN="$(scripts/dev-rust.sh --print-target-dir)/debug/python_checkpoint_migrate"
"$BIN" inspect "$SOURCE"
"$BIN" migrate "$SOURCE" "$TARGET_URI"
```

`inspect` refuses a missing checkpoint shard or a missing `.langgraph_ops.pckl`.
It prints file names, byte sizes, and SHA-256. It prints no pickle values.

`migrate` copies `SOURCE` to a private working directory, decodes that copy,
and writes into an empty database named by `TARGET_URI`. Create that database
first. It refuses a live source when a `.pckl.tmp` file is present, when a
process still has the store as its working directory or bind mount, or when
source hashes change during the copy. It refuses a target that already has
tables, and refuses a target that has another client session. It never writes
`SOURCE`, never drops `SOURCE`, and never runs `pg_restore --clean`.

Completed idle threads with readable messages keep the original thread ID and
checkpoint ID. Empty threads are written with the original thread ID. Pending,
busy, error, and malformed threads are recorded as unsupported. A nonempty
source key that the Quantum `decepticon` schema does not accept stays
unsupported. Empty extra keys do not block migrated-readable. On success the
command prints the target database name, the migrated-readable count, the
unsupported count and whether the source was modified. The migration
command does not switch the Compose configuration or start a run.

`python_checkpoint_migrate verify` checks the existing target schema before
reading the migration receipt. On an empty database it reports missing
migration history and leaves the database empty. A missing receipt in an
initialized database is a separate failure. Preserve the source and target
for investigation in either case.

The migration intent records the PostgreSQL cluster identifier, database
OID and database name. Restoring a dump into another database can preserve
every row while changing that identity. In this case verification refuses
the copy. Keep the original database and its backup. Do not edit the intent
or receipt to make a copy pass. A successful backup comparison alone does
not establish that migrated sessions can resume.

---

## Interactive Terminal UI

The interactive CLI is built with React 19 + [Ink](https://github.com/vadimdemedes/ink). It streams events from the Quantum agent runtime in real time.

### Keyboard shortcuts

| Key | Action |
|-----|--------|
| Enter | Send the prompt or confirm the selected command/menu item |
| Tab | Complete the selected command or argument |
| Shift+Enter / Alt+Enter / Ctrl+J | Insert a newline; `\` then Enter also works |
| Up / Down | Move through suggestions, multiline input, or prompt history |
| Ctrl+R | Search prompt history; Enter restores a match, Esc returns |
| Ctrl+G | Edit the prompt in `$VISUAL` or `$EDITOR` |
| Left / Right, Home / End | Move by character or to the current line start/end |
| Ctrl+Left / Right, Alt+B / F | Move by word; punctuation separates words |
| Backspace / Delete | Delete before/after the cursor |
| Ctrl/Alt+Backspace, Ctrl+Delete / Alt+D | Cut the previous/next word when the terminal reports modifiers |
| Ctrl+A / E | Current line start/end (terminal convention, not Select All) |
| Ctrl+K / U / W, Ctrl+Y | Cut to line end/start or previous whitespace token; paste the last cut |
| Ctrl+_ | Undo the last input edit and restore the cursor |
| Alt+P | Open the configured model picker, preserving the draft |
| `?` on empty input | Toggle keyboard help; `?` inside a prompt stays literal |
| Ctrl+D on empty idle input | Press twice within 800 ms to exit; with text, delete forward |
| Ctrl+O | Toggle compact output and transcript detail |
| Ctrl+C | Pause a run and press again within 500 ms to cancel. When idle, Ctrl+C clears a draft first. If cancellation fails after a run ID arrives, press Ctrl+C with an empty prompt to retry before starting another run. Press Ctrl+D twice to exit without retrying |
| Esc | Close the focused menu/search first; otherwise pause an active run without discarding queued messages. Return from transcript before pausing; idle Esc can clear waiting messages |

Shift+Enter needs a distinct terminal key sequence. Compatible Kitty/WezTerm/Ghostty terminals negotiate enhanced keys automatically; unsupported terminals keep their existing input mode. If a terminal sends ordinary Enter for Shift+Enter, use `\` then Enter or Ctrl+J. Decepticon does not rewrite terminal settings.

Drafts and the latest 200 distinct prompts persist per API endpoint and engagement.
They are private local files beneath `DECEPTICON_STATE_DIR`, `DECEPTICON_HOME`, or
`~/.decepticon` (in that order). Large pasted prompts keep their full content while
the editor displays a small window around the cursor. Terminal IME composition
remains dependent on the user's terminal; use Ctrl+G for longer input if needed.

### Modes and monitoring

New and existing engagements open in **Red / Decepticon**. Creating an engagement
asks for its name, targets and exclusions with an explicit scope preview.
Selecting Red does not add targets; scope enforcement still applies. `/mode` opens a searchable Plan/Red/Blue
picker. `/mode plan`, `/mode red`, and `/mode blue` are available; `/mode red approve`
is a retired command. The footer shows mode, agent, session and model/runtime
details when reported. Use `/status` for connection diagnostics; the old
`connected` footer label is not a current readiness signal.

Blue monitoring is independent of the selected conversation. While you talk to Red,
Blue notices still arrive. Compact notices link to `/alerts`; full analysis appears
only when requested. The footer distinguishes monitor connectivity, collector
coverage, AI analysis state, and unread notices. Unknown coverage is not healthy
coverage. Up to 500 recent structured notices are held in memory; older incidents
remain available through `/blue incidents` and the monitor's APIs.

### Sessions and waiting messages

- `/resume` returns to a paused checkpoint or opens the session picker when idle.
- `/sessions` searches the current engagement, including conversations beyond the
  previous 20-entry limit. `/sessions all` lists all engagements; select a session
  from the corresponding engagement to resume it.
- `/sessions legacy` lists conversations created without scope metadata. Linking
  one requires an explicit confirmation and rejects a checkpoint with a different
  engagement/workspace. Conversations are retained; they are not deleted.
- `decepticon --resume` opens the picker; `decepticon --resume <thread-id>` restores
  a specific session; `decepticon --continue` restores the latest scoped session.
  Startup restoration preserves the assistant and pending operator question.
- Messages sent while the agent works form a FIFO queue. `/queue` removes a
  selected message, `/queue edit N <message>` edits it, and `/queue clear` clears
  waiting messages. A paused run retains its waiting messages.

### Slash commands

| Command | Description |
|---------|-------------|
| `/help`, `/?` | List registered commands, aliases and shortcuts |
| `/shortcuts` | Show the keyboard shortcut reference |
| `/version`, `/about` | Show the running deployment version and CLI runtime |
| `/pwd`, `/cwd` | Show the target workspace and CLI process directory separately |
| `/clear`, `/new` | Start a fresh conversation when idle with no queued messages; saved server-side conversations remain |
| `/file <path>` | Read a prompt from a file |
| `/resume [message]` | Continue a paused run, or choose an existing conversation |
| `/sessions [all \| legacy]` | Browse saved conversations |
| `/mode [plan \| red \| blue]` | Select the conversation mode |
| `/plan` | Enter optional Plan mode; send the planning message afterward |
| `/model [model-id \| clear]` | Search the model catalog and select an override |
| `/agent` | Inspect or select an orchestrator |
| `/plugins` | Inspect agent bundles; the v3.0.0 Quantum API does not support live toggling |
| `/doctor` | Inspect this session's scope, RoE, workflow pins, model and budget |
| `/scope import <file> --confirm` | Create missing scope from an operator-reviewed file |
| `/status` | Inspect the session, routing override and connections |
| `/queue [clear]` | Manage waiting messages; `/queue edit N <message>` edits one |
| `/alerts [incident-id]` | Inspect retained Blue incidents and full investigation details |
| `/export [markdown \| json] [path]` | Write the current conversation to a new private file |
| `/blue up 127.0.0.1:3000` | Show host setup instructions for the external Blue sensor |
| `/blue status \| verify \| sources \| events \| incidents \| metrics \| analyze \| stop` | Inspect or manage Blue collection |
| `/quit`, `/exit` | Exit the chat; services stay running |

`/model` displays a catalog, not a claim that all providers are authenticated.
The footer shows a session override when present; automatic routing is labeled as
such, rather than guessing which model will serve the next request.

Aliases appear in both `/help` and slash autocomplete. `/plan` takes no arguments;
send your planning message after the mode changes. `/new` takes no title or prompt
argument and resets the active conversation's event state and thread, like `/clear`.
Previously printed terminal scrollback remains available.
It does not delete saved sessions or change the engagement, target scope or mode.
Finish or cancel paused/active work and handle `/queue` before using it.
`/quit` and `/exit` disconnect the CLI stream; server work continues. Messages
still waiting in the local queue are not submitted after exit.

#### Example: optional planning, then a separate conversation

1. Enter `/plan`, then send a planning message after the mode changes.
2. Use `/status` to inspect the current session and connections.
3. Finish or cancel the run and review `/queue`. Use `/sessions` to find saved
   conversations if you need to return to them later.
4. Enter `/new` to start another conversation in the same mode and engagement.
   This does not switch back to Red; use `/mode red` explicitly when appropriate.

These commands were checked against the v3.0.0 launcher and TUI command
registry. Compare `/version` with [version history](../CHAGELOG.md); merging
source does not update an installed launcher or CLI image. See
[upgrade behavior](cli-experience.md#upgrade-behavior).

These conveniences follow the official [Claude Code commands](https://code.claude.com/docs/en/commands),
[Codex CLI commands](https://learn.chatgpt.com/docs/developer-commands?surface=cli)
and [Gemini CLI commands](https://geminicli.com/docs/reference/commands/).
Their similarly named commands can have broader behavior: Decepticon's `/plan`
selects its existing optional planner, `/about` reports version/runtime, and `/pwd`
distinguishes the mounted target workspace from the CLI process directory.
Context compaction, chat forking and permission controls require separate runtime
support; no shortcuts for those capabilities are registered here.

### Read-only diagnosis and export

Run `decepticon doctor` or `decepticon doctor --json` on the host. Required checks
cover configuration, authentication presence, Docker, Compose and the Quantum agent. The doctor check name remains `langgraph` because that is still the Compose service and host `/ok` contract.
Opscontrol and Blue are reported separately as optional capabilities. Checks have
bounded timeouts and print recovery commands; they never start, stop or reset a
service, rotate credentials, or print secret values. Authentication presence does
not establish that a remote provider login remains valid. A failed required check
returns a nonzero exit status; optional unavailable components do not.

`doctor --json` alone prints the regular diagnostic report in JSON.
To preview the support report, use `decepticon doctor --share` or
`decepticon doctor --share --json`.
Neither preview saves nor uploads the report. Both omit
probe messages, recovery commands, paths, endpoints, credentials, and
engagement or session data. The report lists check outcomes and observable
core container states, image identifiers, architecture, OOM exits, and configured
memory limits for the selected stack. The report includes the SHA-256 fingerprints
of the local Compose and LiteLLM configuration files, and flags official image
version tags that differ from the launcher. A fingerprint identifies local bytes;
it is not a signature or proof that the file matches a release. The sandbox mount
status does not disclose its source or check which engagement owns it. A rejected
attach distinguishes a missing mount from a mount that does not match the selected
engagement. Model configuration presence is separate from provider response, which
is not tested. `--share` cannot be combined with `--deep` or `--engagement`.

The `langgraph` check verifies host-side `GET /ok` and then
`POST /assistants/search` for an exact `graph_id: decepticon` registration.
Docker's internal healthcheck only verifies `/ok` inside its container. A healthy
container therefore does not establish host connectivity or assistant readiness.
Startup and doctor now report the failed endpoint, transport error or HTTP status,
invalid catalog, or missing graph separately. The startup deadline bounds both
requests and retry delays; `DECEPTICON_STARTUP_TIMEOUT_SECONDS` remains available
for genuinely slow graph initialization. Increasing it does not repair an
unreachable published port.

The same startup budget now controls LiteLLM and the Quantum agent's Compose healthcheck
grace, so a fixed shorter health window cannot end startup first. Export a positive
integer in the launcher's environment, for example
`DECEPTICON_STARTUP_TIMEOUT_SECONDS=1200 decepticon start`. The default is 600
seconds; invalid launcher values fall back to 600. A successful readiness probe
marks the service healthy immediately, and the launcher still fails when its
overall wait expires. Running Compose directly requires a valid duration value.

For a host connectivity failure, check `LANGGRAPH_PORT` in the installation's
`.env` and compare `docker port decepticon-langgraph 2024/tcp` with that value
(use the corresponding container name for a named stack). Then test the host
endpoint with `curl --connect-timeout 3 --max-time 5 http://127.0.0.1:2024/ok`,
substituting the configured port. Keep the containers and data in place for
diagnosis; do not reset credentials or database volumes to address a network
timeout.

`/export json` and `/export markdown` export the current conversation only. Default
exports go to the selected workspace's `exports/` directory. Explicit paths are
relative to the CLI process, which runs inside the container for installed users.
Files use owner-only permissions and existing files are never overwritten. Exports
can contain the complete local evidence supplied in the conversation. MCP remains
the structured agent execution interface; `doctor --json` is diagnostics, not a
headless agent runner.

See [CLI experience and compatibility](cli-experience.md) for upgrade details and
reference designs.

---

## Environment Variables

These can be set in your `.env` file (configure with `decepticon onboard`) or as shell environment variables.

### Required (at least one LLM key)

| Variable | Description |
|----------|-------------|
| `ANTHROPIC_API_KEY` | Anthropic Claude API key |
| `OPENAI_API_KEY` | OpenAI API key (fallback) |
| `GEMINI_API_KEY` | Google Gemini API key (fallback) |
| `MINIMAX_API_KEY` | MiniMax API key (fallback) |

### Model Configuration

| Variable | Default | Description |
|----------|---------|-------------|
| `DECEPTICON_MODEL_PROFILE` | `eco` | Tier preset: `eco` (per-agent), `max` (all HIGH), or `test` (all LOW) |
| `DECEPTICON_AUTH_PRIORITY` | (built-in order; see [Models](models.md)) | Comma-separated AuthMethod priority — first method primary, rest are fallbacks. When unset, the factory's built-in `_DEFAULT_AUTH_PRIORITY` order applies. Methods whose credential isn't configured are skipped at runtime. |
| `DECEPTICON_AUTH_CLAUDE_CODE` | `false` | Set `true` to route Anthropic models via Claude Code OAuth (`auth/claude-*` in LiteLLM) |
| `DECEPTICON_AUTH_CHATGPT` | `false` | Set `true` to route OpenAI models via ChatGPT subscription OAuth (`auth/gpt-*`) |
| `DECEPTICON_AUTH_GEMINI` | `false` | Set `true` to route Google models via Gemini Advanced OAuth (`gemini-sub/*`) |
| `DECEPTICON_AUTH_COPILOT` | `false` | Set `true` for Microsoft Copilot Pro OAuth (`copilot/*`) |
| `DECEPTICON_AUTH_GROK` | `false` | Set `true` for Grok subscription OAuth via `grok login` (`grok-sub/*`) |
| `DECEPTICON_AUTH_PERPLEXITY` | `false` | Set `true` for Perplexity Pro OAuth (`pplx-sub/*`) |
| `OLLAMA_API_BASE` / `OLLAMA_MODEL` | unset | When set, registers `ollama_chat/<OLLAMA_MODEL>` and enables the `ollama_local` AuthMethod |

See [Models](models.md) for the full Tier × AuthMethod matrix and chain examples.

### Infrastructure

| Variable | Default | Description |
|----------|---------|-------------|
| `LITELLM_MASTER_KEY` | Generated during onboarding | LiteLLM proxy admin key |
| `LITELLM_SALT_KEY` | Generated during onboarding | Encrypts provider credentials stored in LiteLLM |
| `POSTGRES_PASSWORD` | Generated during onboarding | PostgreSQL password |
| `NEO4J_PASSWORD` | Generated during onboarding | Neo4j password |

Older installations that still use the public Compose fallback credentials are
upgraded on the next `decepticon start`. The launcher backs up `.env` to
`~/.decepticon/.env.before-credential-migration`, rotates the LiteLLM admin
key and database passwords without deleting existing data, and retries safely
if the upgrade is interrupted. Each Compose project sharing the same
`DECEPTICON_HOME` upgrades its own database volumes on its first start after
the shared `.env` changes. It retains an old LiteLLM encryption salt when
needed so credentials already stored in the database remain readable. The
backup contains secrets and is written with owner-only permissions.

### Ports (optional)

| Variable | Default | Description |
|----------|---------|-------------|
| `LANGGRAPH_PORT` | `2024` | Quantum agent API port. The variable keeps its historical name. |
| `LITELLM_PORT` | `4000` | LiteLLM proxy port |
| `POSTGRES_PORT` | `5432` | PostgreSQL port |

Neo4j host ports are configurable with `NEO4J_HTTP_PORT` (default `7474`) and
`NEO4J_BOLT_PORT` (default `7687`); both bind to loopback in Compose.

### C2 Framework

| Variable | Default | Description |
|----------|---------|-------------|
| `COMPOSE_PROFILES` | _(empty)_ | Explicit profile override. Leave empty for normal use — heavyweight workloads are spawned on demand by the orchestrator via `ops_start(...)` ([ADR-0006](adr/0006-agent-driven-container-lifecycle.md)). |

Set explicitly only when you want a workload up at launch — e.g. `COMPOSE_PROFILES=cli,c2-sliver,ad,reversing` for CI regression runs against the whole matrix.

Currently allowlisted workloads (the agent can call `ops_start("X")` for any of these): `ad`, `c2-sliver`, `c2-havoc`, `reversing`, `cloud`, `mobile`, `phishing`, `forensics`, `ics`, `iot`, `supply-chain`, `wireless`. Future C2 frameworks (Havoc, Mythic) plug in as additional `c2-*` profile services.

### Observability (optional)

| Variable | Description |
|----------|-------------|
| `LANGSMITH_TRACING` | Set to `true` to enable LangSmith tracing |
| `LANGSMITH_API_KEY` | LangSmith API key |
| `LANGSMITH_PROJECT` | LangSmith project name (default: `decepticon`) |

### Debug

| Variable | Description |
|----------|-------------|
| `DECEPTICON_DEBUG` | Set to `true` for verbose debug output |
