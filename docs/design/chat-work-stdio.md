# Native work host pipe boundary

The Tauri host owns the work server process and its stdin/stdout pipe handles. A
127.0.0.1 port is not a process identity: after a child exits, another local
process could bind its former port before a request connects and receive a
bearer token and the first chat message. The native work path uses framed
stdio so requests can only reach the launched child's pipe. Existing
`work_server --home PATH --port PORT` clients retain the authenticated loopback
protocol, including optional `--watch-parent-stdin`.

| Option | Identity and lifetime | Cost |
| --- | --- | --- |
| Pinned TLS on loopback | Authenticate a generated child certificate before sending a request; still handle key exchange, certificate storage and port reuse | More crypto and transport state in a local-only path |
| Length-prefixed stdio | Pipe handles are inherited from the launched child; EOF on parent exit ends the child and releases its home lease | One bounded local request at a time |

Choose stdio for Tauri. `--stdio` opens `WorkStore`, acquires the existing
single-home lease, and writes a readiness frame. Every frame is a 4-byte
big-endian length followed by JSON, with a ceiling of 6,292,480 bytes. This
allows a 1 MiB first message even when each byte is encoded as a six-byte
Unicode escape. Zero, truncated, oversized and malformed requests end the
process without dispatch. The host closes the child on a response read/write
error, malformed response or timeout. It never automatically replays `create`;
the renderer's content-bound request ID supports explicit retry/recovery.

Requests are tagged `create`, `list`, `get`, `first_message`, and `provision`.
Each valid request receives exactly one `{"ok": ...}` or
`{"error":{"code":"..."}}` frame. Shared `WorkView` and `FirstMessageView`
projections use the same `WorkStore` as HTTP. A mutex serializes Tauri commands
and child replacement. The renderer only sees the existing five typed Tauri
commands, not pipe handles, a port or a secret. No model, RoE approval,
execution or sandbox behavior is added here.
