# Private local work service

The first desktop chat message must create a durable work before any model
call. The host service owns the SQLite-backed `WorkStore` and its protected
paths. A renderer only sees typed work and message views.

Two shapes were considered:

| Shape | State owner | Consequence |
| --- | --- | --- |
| Link the Quantum runtime into Tauri and call `WorkStore` by IPC | Tauri process | Couples the desktop binary and build to the full agent runtime and its dependencies. |
| Run a dedicated work service with a private loopback protocol | One long-lived host process | Keeps the desktop on one intended state owner and a narrow contract while the agent lifecycle evolves separately. |

The second shape is implemented. `work_server` takes an absolute Decepticon
home and a port (normally `0`), binds only IPv4 loopback, and reads exactly 32 raw
secret bytes from stdin before listening. The host must close stdin after
writing the secret and keep the resulting process and token private. Successful
startup writes one bounded JSON line such as `{"port":49152}` to stdout after
the store opens and the listener binds, then flushes it. Port 0 lets the
service claim its own port without a reserve-and-release race. Every loopback
request supplies the lowercase hex secret as `x-decepticon-work-auth`; the
service compares it in constant time. No secret enters an argument, URL,
environment variable, response or log. The protocol is private to the host,
not an agent tool or a browser-facing public API.

On Linux, macOS, and Windows, the same routes also listen on the OS-protected local
attach endpoint. `work_server --attach-endpoint --home ABSOLUTE_PATH` prints a
JSON endpoint without reading a secret or opening the work index. The Tauri
host probes that endpoint before spawning a server. If another service wins
the home lease during startup, it retries the protected endpoint for a bounded
interval. It sends no bearer token over this transport; Unix peer UID checks
or the Windows current-user pipe ACL provide its local admission boundary.
On Linux the Unix socket sits in `/run/user/<uid>` or a validated
`/tmp/decepticon-work-<uid>` directory. On macOS the socket sits in a private
short `TMPDIR` when that directory is safe, otherwise in a validated
`/private/tmp/decepticon-work-<uid>` directory after resolving the `/tmp`
symlink. The Darwin path stays within the 104-byte Unix socket limit.
Only a Tauri-owned child uses the loopback token. An attached connection never
owns or terminates the existing server. Transport or malformed-response loss
discards the connection without replaying a write; the next operator action
reconnects, and request IDs preserve explicit retry semantics.
On Linux, macOS, and Windows, a server started by Tauri stays available after the
window exits. Tauri requires a responsive protected attach endpoint before it
returns from startup. If that endpoint is unavailable, it stops and reaps the
new child rather than leaving a service that other clients cannot reach. A
cancelled startup also terminates its child before the endpoint is ready.

`POST /v1/works` accepts `{request_id, first_message}` and returns a
`WorkView`. Repeating the same ID and bytes returns the same work; changing
the message for an existing ID returns `409 request_conflict`. The first
message and work row commit together. `GET /v1/works` returns up to 100 works
per page using `limit` and `offset`; `GET /v1/works/{id}` and
`GET /v1/works/{id}/first-message` recover one work and its first turn.
`POST /v1/works/{id}/provision` verifies and publishes that work's separate
private workspace and trusted state. It moves a recoverable work from
`Provisioning` to `Interviewing`, or reports `needs_attention` if its paths
are unsafe. The desktop may retry provisioning after restart. Request bodies
are capped at 6,292,480 bytes, enough for a fully JSON-escaped 1 MiB first
message plus envelope. Response size is bounded by the message and page caps.

`POST /v1/works/{id}/intake-turns` accepts `{request_id, content}` only after
path provisioning. It commits a pending user turn before any model call.
Repeating the same work/request ID and bytes returns that turn; changed bytes
return `409 request_conflict`. `GET /v1/works/{id}/intake-turns` returns one
ordered turn after `after_sequence` (default `0`), or an empty page. The
existing first message is the first timeline turn, including for upgraded v0
and v1 work indexes. One turn per page bounds escaped 1 MiB messages. The
timeline is stored under trusted host state and survives service restarts.
The loopback routes require the same private service secret as every work route.

### Saved composer for an existing work

The native client uses the same Tauri-owned `work_server` child as for
`work_get` and `work_timeline`. For an existing Work ID, the private draft
contract is:

| Request | Response |
| --- | --- |
| `GET /v1/works/{id}/draft` | `200` with `{"work_id":"…","content":"…","request_id":null,"revision":0}` (an untouched composer has empty content and revision zero). |
| `PUT /v1/works/{id}/draft` | Takes the same JSON shape with the last observed revision. On success `200` returns the next revision. Send `content: ""` and `request_id: null` to clear; clearing also increments the revision. |

The URL and body must contain the same canonical Work ID or the write returns
`400 invalid_input`. A well-formed but unknown Work ID returns `404 not_found`.
A stale revision returns `409` with `{"code":"draft_conflict","current_revision":N}`.
On conflict, fetch the current draft and keep the local unsaved text for the
operator to reconcile; do not silently retry with the newer revision.
Content is stored verbatim, including spacing and line breaks, and must
occupy at most 1,048,576 UTF-8 bytes. An optional request ID uses the same
1–128 byte limit and no-control-character rule as intake submission. A blank
or whitespace-only draft cannot carry a request ID. The existing wire-body
cap and host-only authentication header apply to both draft routes.

For [#1525](https://github.com/BitterSecurity/Decepticon/pull/1525), the host
seam is `clients/desktop/src-tauri/src/work.rs`: implement native
`work_draft_get(id)` and `work_draft_save(id, content, request_id, revision)` through
`WorkRuntime::request`, using `work_path(&id, "/draft")` and duplicating the
captured ID into the PUT body. Register the commands in the existing Tauri
invoke handler; expose them through `clients/desktop/src/work-api.ts` as
`invoke<WorkDraft>("work_draft_get", { id })` and
`invoke<WorkDraft>("work_draft_save", { id, content, requestId, revision })`, where
`WorkDraft` uses the JSON field names above. The `requestId` invoke argument
maps to `request_id` in the private HTTP body.
The renderer must bind saves and responses to the captured Work ID, not
whatever row is selected when a request completes. Keep writes ordered per
work, discard stale load results, and clear only the draft that was sent,
not edits made since. Save a stable request ID before attempting a send;
after an interrupted send, retry the same Work ID, request ID, and submitted
bytes (the preview trims composer text for submission). The service stores
drafts independently of submitted turns: it never submits or clears them
automatically.

Only existing works use these routes. The unsaved **New work** composer and
browser preview are outside this contract. The native Tauri package uses these endpoints through the same-user local
transport. The database upgrades to schema v4 in place, preserving works,
turns, and v3 work drafts; older binaries cannot open the upgraded index.

When the owned `work_server` has a configured Decepticon model, provisioning
or submitting a turn schedules the tool-free intake graph. The worker claims
the turn before invocation, stores the assistant reply with `completed`, and
marks interrupted claimed turns `uncertain` at startup. A model setup error
leaves the turn pending. Uncertain or blocked turns stop automatic dispatch;
the service never silently retries a possibly completed call. The graph reads
the bounded saved work transcript and cannot approve RoE or create a sandbox.
The native host still needs to present model setup and turn status clearly.

## Work execution routes

These routes use the same private authentication as the other work routes. The [work-owned OpenShell sandbox](work-owned-openshell-sandbox.md) design records the durable intent, binding, daemon, and Quantum run contract.

| Request | Effect |
| --- | --- |
| `POST /v1/works/{id}/execution-intents` | Records one immutable intent and a `pending` reconciliation. The body names the client request ID, approved candidate and version, turn and sequence, operator action, RoE digest, and policy digest. Product configuration supplies the pinned image. This request leaves OpenShell untouched. |
| `GET /v1/works/{id}/execution-intents/current` | Reads the stored intent. |
| `POST /v1/works/{work}/execution-intents/{intent}/admission` | Starts or resumes one reconciliation step. The body must be empty. |
| `GET /v1/works/{work}/execution-intents/{intent}/admission` | Reads reconciliation state. |
| `POST /v1/works/{work}/execution-intents/{intent}/runtime` | Attaches or reuses the managed daemon for the exact binding. The body must be empty. |
| `GET /v1/works/{work}/execution-intents/{intent}/runtime` | Reads process-local attachment. |
| `POST /v1/works/{work}/execution-intents/{intent}/quantum-invocations` | Starts, retries, or resumes the pinned Quantum run. |
| `GET /v1/works/{work}/execution-intents/{intent}/quantum-run` | Reads the durable run and a bounded event page. |

The desktop host still owns process startup, token delivery, and shutdown.
The process holds a per-home OS lease before announcing a port. The
[single-instance design](chat-work-single-instance.md) describes its
coordination and same-user limitations. The Tauri host must still own one
instance and discovery for desktop requests. SQLite serializes concurrent
database transactions; the lease keeps cooperating service processes from
publishing paths concurrently.
The host must also keep the child process handle associated with its announced
port. If the child exits, the host must discard the port and token before
sending another request, since another local process could reuse that port.

The [local verification record](../verification/rust-chat-work-local-service-20261217.md)
contains the Linux and Windows protocol test results and the remaining build
gate.
