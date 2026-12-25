# Rust Quantum local session status

Status: proposed. This command extends the session list merged in PR #1334.

The `quantum_local session` command reads one existing thread from the local
Quantum API. The caller supplies the engagement slug, expected workspace path
and canonical thread UUID. The CLI checks the Rust protocol first, then requests
`GET /threads/{id}`. It requires the returned ID, engagement and workspace to
match exactly. It accepts a supported assistant, a valid update time and one of
the server's `idle`, `busy`, `interrupted` or `error` thread states.

The output contains the schema version, `unverified_server_metadata` label,
engagement, thread ID, assistant ID, thread status and update time. The CLI
discards the rest of the server record, including metadata, values, errors,
configuration, checkpoint data and paths. Responses share the existing 64 KiB,
three-second, no-proxy and no-redirect HTTP bounds. The command sends no write
or run request.

A direct JSON pass-through would expose private state and let server fields
become an unintended desktop contract. The typed projection keeps one
allowlist at the CLI boundary. The list and detail commands use the same
engagement, workspace, assistant and time validation.

The local API can be unauthenticated. Matching metadata is a filter, not an
authorization decision or proof that the selected process owns the workspace.
The desktop host must pin the executable and service process, then check its local read
grant before showing this status. The thread status does not identify an active
run or authorize resume, cancellation, transcript access or target action.
