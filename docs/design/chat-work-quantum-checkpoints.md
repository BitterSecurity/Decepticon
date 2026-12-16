# Work-owned Quantum checkpoints

The desktop work host needs a durable Quantum thread for each claimed run. Its
checkpoint must stay outside the OpenShell-mounted workspace.

| Storage | Constraint |
| --- | --- |
| A second SQLite file under each work's trusted state | Adds another mutable path that needs platform-specific owner and rename checks. |
| Quantum tables in the existing WorkStore index | Reuses the protected index and keeps thread selection in the trusted host. |

Choose the WorkStore index. `WorkCheckpoint` holds a `Saver`, a retained
`WorkStore` guard and a thread ID derived from the claimed work ID, intent ID
and generation. `open_checkpoint`
checks the exact current claim before and after opening the saver. The SQLite
connection uses the index in read/write mode without creating a new file, WAL
through the Quantum saver, full synchronous writes and a five-second busy
timeout. The guard is the last field dropped, so it keeps the Windows index
handle open while the owned saver closes. The Saver and thread ID are
crate-private until the work host adds a bound invocation method. That adapter
must not clone the saver beyond `WorkCheckpoint`'s lifetime. No path or thread ID
comes from a UI request.

On Windows, `WorkStore::open` holds `index.sqlite` without sharing delete access;
that prevents a rename while the service owns the store. On Linux, the index
path is checked before SQLx opens it, but this unit does not prove that a
same-user process cannot swap the path before the saver opens it. The sandbox
cannot access the protected state directory. A future threat model that treats
same-user processes as hostile needs a handle-bound SQLite open.

The saver is a storage prerequisite, not an execution permission. The desktop
host still needs `WorkBinding`, live admission, a shared graph, a bounded event
stream and explicit Start handling. A restart may inspect checkpoints but must
not replay a run whose outcome is uncertain.
