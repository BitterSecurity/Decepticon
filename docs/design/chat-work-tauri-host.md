# Tauri work host boundary

This document records the earlier loopback implementation. The current native
transport uses [framed stdio](chat-work-stdio.md); the typed command boundary
and WorkStore ownership below remain applicable.

The desktop must commit the first chat message to the protected work index
before starting an intake model. This unit connects the native host to the
private Rust work service; it does not change the renderer or start a model.

| Shape | Secret and process owner | Consequence |
| --- | --- | --- |
| Expose the work service's loopback URL to React | Renderer | Any WebView script would hold the bootstrap secret and could call privileged provisioning routes. |
| Keep the child, URL and secret in one Tauri state and expose typed commands | Native host | The renderer receives only work and first-message views; the host controls startup, request bounds and shutdown. |

Choose the native-host state. `WorkRuntime` owns at most one `OwnedWorkChild`.
The child is started lazily with an absolute Decepticon home. It reads a random
32-byte secret and a parent-watch completion frame from stdin; the host holds
the write end for the child lifetime. The child binds `127.0.0.1:0` itself. The
host accepts exactly one bounded JSON startup line containing a nonzero port
and keeps that port with the child handle. On shutdown it kills and waits for
the child. A process exit invalidates that handle, port and token together;
the next command may start a new process against the same durable work index.

The host sends a private authentication header through a no-proxy,
no-redirect loopback client. It exposes these typed Tauri commands:

```text
work_create(request_id, first_message) -> WorkView
work_list(offset, limit) -> Vec<WorkView>
work_get(id) -> WorkView
work_first_message(id) -> FirstMessageView
work_provision(id) -> WorkView
```

One mutex serializes the host's requests and child replacement. The work
service remains the state owner; the Tauri state is a transport owner only.
The selected home follows the launcher's `DECEPTICON_HOME` or user home plus
`.decepticon` rule, and an explicit override must be absolute.

The work server now holds a cross-process lock for participating instances
using one home. A child can exit between a
liveness check and TCP connection; a replacement listener at the same port
could receive a request. The host discards a known exited child and treats
transport failure as failure, but the private protocol will need an identity
proof or owned transport to close that race against a malicious local process.
`Drop` kills and waits for the child on normal host teardown. A forced Tauri
exit closes its write end of the parent pipe; the child then stops serving and
releases the same-home lease. Existing standalone callers retain the 32-byte
secret plus EOF bootstrap. [Parent lifetime](chat-work-parent-lifetime.md)
records the protocol and real-process verification boundary.

Accepted by the implementation owner for this unit: typed native commands
and one host process state. Any changed ownership or renderer-visible secret
needs a new design review.
