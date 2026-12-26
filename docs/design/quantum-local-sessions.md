# Rust Quantum local session metadata page

Status: proposed. This is a read-only follow-up to the Rust `quantum_local`
protocol and bundle inventory CLI. It does not establish a desktop session.

## Shape decision

Two shapes were considered. A new `/_decepticon/local/sessions` operator API
route could enforce an engagement filter on the server, but would duplicate the
Quantum API's existing `/threads/search` route and need a separate source of
trusted engagement ownership that the local server does not yet have. The
chosen shape extends the existing `quantum_local` binary with one bounded
`sessions` command. It uses the standard Quantum API search route after the
existing protocol version and runtime check. The server owns thread records;
the CLI owns display projection and transport bounds. The protocol response
does not advertise session search as an operator capability.

The CLI accepts an explicit engagement slug, expected runtime workspace path,
and one page size and offset. It
sends `POST /threads/search` with exact engagement and workspace metadata, descending
`updated_at` sort, a page size from 1 to 20, and offset from 0 to 10,000. The
request does not start a run or mutate a thread. It accepts only an array of at
most the requested page size, and rejects any row whose engagement or workspace
metadata is missing or differs. It also rejects missing/unsupported assistant IDs, empty
thread IDs or timestamps, duplicate IDs, malformed JSON and responses over
64 KiB. It accepts top-level `decepticon`, `soundwave` and Rust `autohunt`
assistant metadata, plus `autobot` for existing CLI metadata; the current
Rust graph roster has no `blue_cell` or `autobot` graph. It prints only thread
ID, supported assistant ID and update time. It
does not print title, workspace path, checkpoint or messages. A full page
supplies a next offset as a pagination hint; the CLI does not claim a stable
snapshot across pages.

Caller-supplied engagement and workspace values and matching metadata are
filters, not authorization. A legacy `/workspace/<slug>` binding is not silently
accepted when `/workspace` is selected.
The local HTTP endpoint may be unauthenticated under the ordinary trusted-host
assumptions. An embedding desktop client must bind the selected installation
and service process, verify workspace and engagement ownership, and enforce
separate observation and control grants before showing or acting on a thread.
Legacy metadata needs explicit adoption outside this command. No session
resume, transcript, SSE, model, sandbox, target action or migration is claimed.

## Measurement

Acceptance uses a real in-memory `quantum-agent-api` HTTP router with thread
records created through its API, combined with the Decepticon operator router.
It checks scoped paging, descending update-time order, foreign engagement and
workspace, and legacy
rejection, and that a search does
not create or modify a thread. The actual Decepticon graph server, Postgres
persistence and installed desktop process boundary remain separate gates.
