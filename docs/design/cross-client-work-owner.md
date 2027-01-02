# One Work owner for desktop, CLI, TUI, and MCP

Status: design decision, 2026-12-17. This decision closes the client discovery
gap in the [desktop integration plan](desktop-stack-integration-20261217.md).
It does not claim that the clients share a Work yet.

## Why the current paths cannot be joined by a mode switch

The current Go launcher starts the Python LangGraph service by default. The
CLI sends its chat through the LangGraph SDK and records a thread ID. The
desktop preview in [#1525](https://github.com/BitterSecurity/Decepticon/pull/1525)
instead owns a `work_server` child through Tauri, sends a private secret over
stdin, and stores a Work ID in the Rust `WorkStore`. The tool-free Quantum
intake runner in [#1526](https://github.com/BitterSecurity/Decepticon/pull/1526)
operates on that saved Work timeline.

Those are separate identities and state owners. A CLI thread ID cannot stand
for a Work ID. Starting a second `work_server` for the same home fails its
exclusive [server lease](chat-work-single-instance.md). Sending an unscoped
engagement to Python Soundwave Plan also fails before its first model call:
the real OpenShell backend requires a published `plan/roe.json`. The
launcher change in [#1571](https://github.com/BitterSecurity/Decepticon/pull/1571)
therefore remains a draft until the launcher can hand the user to Work intake.

## Choose one local service owner

| Shape | What owns the Work | Result |
| --- | --- | --- |
| A. Each client opens `WorkStore` or starts its own `work_server` | Multiple processes | Conflicts with the per-home lease and splits intake dispatch, approval, and later sandbox admission. |
| B. Desktop owns a child and other clients connect through the desktop | Tauri | The CLI depends on a visible desktop session and loses Work access when the app exits. |
| C. A per-home local service outlives each client; every client attaches to it | One `work_server` process | Preserves one writer and lets desktop, CLI, TUI, and MCP open the same Work without a desktop dependency. |

Choose C. The service owns the Work index, intake dispatch, later operator
approval, and later sandbox admission. Clients own presentation and drafts.
The service remains the only process that can turn a Work proposal into an
approved RoE or an admitted run. A model response is never an operator action.

## Attach without sharing a bearer secret on disk

The existing loopback HTTP token is a child bootstrap secret, not a discovery
credential. Keep it private to the service launcher. Give each canonical,
protected Decepticon home one attach endpoint. On Linux, place the Unix domain
socket in the current user's protected `/run/user/<uid>` directory, or in a
validated mode-0700 `/tmp/decepticon-work-<uid>` directory if the first path
is unavailable. Derive the socket name from the canonical home path and
check peer credentials. A socket under the home can exceed Linux's Unix
socket path limit for a long `DECEPTICON_HOME` and prevent even the existing
HTTP service from starting. If no safe short directory exists, keep the
legacy authenticated HTTP service available and disable only local attach.
This is the accepted path deviation for the first Linux implementation.
On macOS, place the Unix domain socket in the current user's private `TMPDIR`
when that directory is safe and the socket path fits Darwin's 104-byte limit.
Otherwise resolve the `/tmp` symlink and use a validated mode-0700
directory under the sticky temp root. Check peer credentials on both Unix
hosts.
On Windows, derive a named pipe name from the canonical home and current user
SID, then restrict its ACL to that SID. The attach endpoint must reject a
different user before accepting a request. Same-user processes remain in the same
trust domain; this endpoint does not claim to isolate mutually hostile
processes running as one user.

The attach endpoint exposes typed Work operations. A client sends a bounded
request and receives a bounded result. The service never returns its HTTP
token, model key, OpenShell credential, or protected state path. Tauri
commands, CLI commands, and MCP tools adapt this contract to their own
interface. The MCP adapter exposes Work reads and proposal submission only.
It exposes no RoE approval or execution command. Tauri and CLI/TUI must show
the exact saved candidate and require a separate operator confirmation before
they call the approval endpoint. The service checks the candidate revision,
exact bytes, and operator receipt as specified in the
[integration plan](desktop-stack-integration-20261217.md).

The attach endpoint authenticates the OS user, not the type of client or the
presence of a person. A process running as that user can call a privileged
operation directly. The assurance here is that model-callable MCP tools and
the OpenShell sandbox have no approval method or access to the endpoint. A
hostile process under the same OS user is outside this boundary.

The current HTTP API can remain as an internal transport while clients move
to the attach endpoint. Do not publish its token in a discovery file or pass
it through a renderer, environment variable, process argument, URL, or log.
The first implementation should prove the attach boundary with Work create,
list, get, provision, and intake turns before adding approval or execution.

## Start, attach, and stop

Each client first tries to attach to the canonical home's endpoint. If it is
absent, one client starts `work_server`; the server acquires the existing
per-home lease before announcing its endpoint. A loser of the launch race
waits for the winner's bounded readiness result and attaches. It must not
delete an endpoint solely because a connection failed. The service verifies
the endpoint path and owner before binding it, and removes only its own
endpoint on clean exit. A crashed process leaves no live OS lease; a new
owner checks the stale endpoint and protected path before replacing it.

The service lifetime is independent of any one Tauri window or terminal.
The first slice can use an explicit service stop command; idle shutdown and
OS startup integration are later lifecycle decisions. A client disconnect
never changes a Work state or marks a model turn complete. The service
reconciles interrupted turns using the saved state in `WorkStore`.

The launcher asks for model settings before entry, then opens or creates a
Work through this service. An unscoped first message enters tool-free Intake
and receives a saved question. A scoped Work still needs exact RoE review and
an explicit run intent before a sandbox exists. The CLI and TUI display the
same Work ID and ordered timeline as the desktop. The old LangGraph session
path remains available only for existing sessions until its behavior is
migrated; it must not silently claim to be the shared Work path.

## Delivery checks

1. Add the local attach protocol and launch-race handling to Rust. Verify two
   independent processes attach to one home, a second home stays separate,
   and a stale endpoint cannot redirect requests to another process.
2. Move the Tauri host from an owned child to the shared attach client. Package
   and reopen the native app. Confirm that its Work remains available after
   the window exits and reopens.
3. Connect the Go launcher and CLI/TUI to the same Work API. In a real
   terminal, create a Work with no RoE, receive a saved Intake reply, and
   reopen that Work in the packaged desktop. Repeat the reverse direction.
4. Expose bounded Work reads and proposal submission through the MCP adapter.
   Prove the model-callable tool list has no approval or run command, and the
   sandbox cannot access the attach endpoint or host secrets.
5. Run the two-Work isolation and approval tests in the
   [integration plan](desktop-stack-integration-20261217.md) before replacing
   the existing execution path. One Work receives at most one admitted
   OpenShell sandbox, and an unapproved Work receives none.

Record each step in its own PR from current `main`. Keep #1571 blocked until
step 3 proves the first unscoped conversation through the actual launcher and
service. Include each proposed product change in `CHANGELOG.md` in its PR;
the separate daily review batch corrects merged status and missed entries.
