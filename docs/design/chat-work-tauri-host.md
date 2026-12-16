# Tauri work host boundary

The desktop must commit the first chat message to the protected work index
before starting an intake model. This unit connects the native host to the
private Rust work service; it does not change the renderer or start a model.

| Shape | Secret and process owner | Consequence |
| --- | --- | --- |
| Expose the work service's loopback URL to React | Renderer | Any WebView script would hold the bootstrap secret and could call privileged provisioning routes. |
| Keep the child, URL and secret in one Tauri state and expose typed commands | Native host | The renderer receives only work and first-message views; the host controls startup, request bounds and shutdown. |

Choose the native-host state. `WorkRuntime` owns at most one `OwnedWorkChild`.
The child is started lazily with an absolute Decepticon home. It reads a random
32-byte secret from stdin, closes stdin and binds `127.0.0.1:0` itself. The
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

The current work service does not yet enforce a cross-process singleton for
one home. A separate unit will add that before this host is considered the
sole writer across multiple desktop instances. A child can exit between a
liveness check and TCP connection; a replacement listener at the same port
could receive a request. The host discards a known exited child and treats
transport failure as failure, but the private protocol will need an identity
proof or owned transport to close that race against a malicious local process.
`Drop` cleans up a child on normal host teardown. A forced Tauri process exit
does not run `Drop`, so a surviving `work_server` can retain the same-home
singleton lease and block a desktop restart. A Windows kill-on-close Job
Object and an equivalent Unix parent-lifetime boundary remain required before
this is considered a complete installed desktop lifecycle.
A narrower cross-platform follow-up is possible: add an explicit
`work_server --watch-parent-stdin` mode that reads the 32-byte secret and a
fixed bootstrap-complete marker, then holds the stdin pipe and exits on EOF.
The host would keep the write end inside `OwnedWorkChild`; normal teardown and
forced parent exit both close it. The existing 32-byte-plus-EOF mode should
stay available for current callers. This is a candidate, not implemented here.

Accepted by the implementation owner for this unit: typed native commands
and one host process state. Any changed ownership or renderer-visible secret
needs a new design review.
