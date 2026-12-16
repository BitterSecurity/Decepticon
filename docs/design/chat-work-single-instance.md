# One local work service per home

## Boundary and candidates

`work_server` opens the protected `WorkStore` before accepting requests. Two
servers for the same canonical Decepticon home could otherwise both publish
work paths. The exclusive lease must be acquired before the listener announces
its port and held until the process exits. SQLite still serializes its own
transactions; it does not own this process-level invariant.

| Shape | State owner | Consequence |
| --- | --- | --- |
| A. OS exclusive lock on `state/engagements/.work-server.lock` | Each server holds one open file handle for its lifetime | Nonblocking acquisition fails when another participating process serves the same home. The kernel releases the lock after a crash. The lock path must be opened without following links and checked under the protected state directory. |
| B. Deterministic localhost port derived from canonical home | Network listener is the lock | A port collision can block an unrelated home and the mapping is host-network global. A port owner does not prove it owns the work index. |

Choose A. Rust 1.100's `File::try_lock` maps to nonblocking `flock` on Unix
and `LockFileEx` on Windows, so the process can keep the file handle alive
without a new locking dependency. A stale file is harmless; file existence
alone never claims ownership. The lock is advisory for other software, while
all `work_server` instances participate. On Unix, another process with the
same user authority can forcibly unlink or replace the lock file and create
a separate inode; this lease is a coordination boundary between cooperating
servers, not a defense against that same-user action.
For Tauri-owned children, the opt-in [parent pipe](chat-work-parent-lifetime.md)
closes when the desktop host terminates abnormally and releases the lease.
Standalone server callers that do not use that mode still own their own
process lifetime.

`WorkStore::acquire_server_lease(&self) -> Result<WorkServerLease>` creates or
opens a private regular file relative to the protected state directory,
rejects links and mismatched ownership, acquires the OS lock without waiting,
and retains the handle. `work_server` obtains the lease after opening the
store and before binding or announcing a port. A lock conflict has a distinct
error for the desktop host to display. The lease is not exposed to agents or
the HTTP API. If acquiring the lock fails, no work request or path publication
can occur from that second process.

The host can start one service and route all renderer requests through Tauri.
When desktop instances use `work_server`, this lock prevents a second instance
using the same home from creating another service owner. A separate home gets
a separate lock file. The home and
protected state must pass `WorkStore::open` checks first; opening the index
before acquiring the lease may run concurrent SQLite migration, which SQLite
serializes, but no client request is accepted until the lease succeeds.
