# Work server lifetime follows its desktop host

This document records the earlier opt-in loopback parent-watch mode. The
current Tauri host uses [framed stdio](chat-work-stdio.md), where closing the
request pipe provides the same parent-exit signal. The compatibility mode
remains available for existing loopback callers.

The Tauri work host owns a child `work_server`, but `Child::Drop` is not an OS
parent-death guarantee. A forced desktop exit leaves a child holding the
same-home server lease and can block recovery. The server must observe a
kernel-owned lifetime signal from its parent.

| Shape | Owner | Consequence |
| --- | --- | --- |
| Windows Job Object with kill-on-close, Linux `prctl` parent-death signal | Tauri host, per platform | Explicit OS confinement, but separate platform implementations and process-launch race handling are required. |
| Opt-in framed stdin held open by Tauri | One parent-held pipe write handle, one child-held read handle | The OS closes the write end on forced parent exit. A blocking child reader signals the server to stop and release its lease. The same path works on Windows and Linux. |

Choose the framed stdin channel for this unit. Existing callers keep the
`work_server --home PATH --port PORT` protocol: exactly 32 secret bytes and
EOF before serving. Tauri adds `--watch-parent-stdin` and writes exactly 32
secret bytes plus one fixed completion marker. An incomplete or wrong frame
fails before `WorkStore::open`, lock acquisition, bind or port announcement.
Tauri then retains `ChildStdin` inside `OwnedWorkChild` for the entire child
lifetime. Closing that handle, whether by normal cleanup or forced process
exit, makes the child's blocking stdin reader complete. Its signal cancels
the server future, closes the listener, and releases the same-home lease.
Unexpected bytes and read errors also stop the service. No renderer command
or model tool receives the pipe or the secret.

The service stays bound to the existing IPv4 loopback API. A local process
could bind the old port between child exit and a host request; this same-user
port-identity limitation remains documented in the host design. The sidecar
still needs to be included and measured in an installable native bundle.

Accepted sketch for this unit: the child owns the watch reader and service
future; the Tauri host owns the write handle and child process. The old
bootstrap protocol remains available for existing clients.
