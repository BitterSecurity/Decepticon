# Quantum local protocol metadata

The Rust Quantum server exposes `GET /_decepticon/local/protocol` for local
clients that need to choose a compatible read-only adapter. Schema version 1
returns the runtime name `quantum-rust` and the implemented operator endpoints:
`role-purpose`, `roe-validate`, `bundle-inventory`, and `roe-preflight`. These values describe this server's
HTTP contract. They do not assert that a Decepticon engagement is running, that
the requester may read a thread, or that a Rust CLI/TUI is qualified.

The response contains no credential, workspace path, engagement, thread or run
identifier. It has no side effect. The existing role-purpose and RoE validation
routes retain their behavior; the server still uses the Quantum API for session
operations. A client must bind its selected installation to the operating
system's executable and process identity and enforce its own access controls.
Loopback reachability and this reply alone are not an installation identity or
execution grant. Network exposure of the local API still requires authenticated
transport.

An unknown schema version or unrecognized capability is unsupported. A client
must not infer new capabilities from the runtime name. Future schema changes
should add an acceptance test against a real server and consumer before changing
the advertised version.

## RoE preflight for local work

`POST /_decepticon/roe/preflight` accepts at most 1 MiB of raw JSON. It reports
the SHA-256 of those exact bytes, a stable `engagement_name` slug, the input
kind (`direct_machine` or `reviewed_operator`), normalized machine targets and
exclusions, the number of authorized windows, and the current compiler's
policy hash. It writes no file and grants no approval or execution authority.
The operator host must compare the returned engagement name and byte digest
with its selected work and approved review card before create-only publication.
Admission must compile and verify the effective policy again.

`notices` lists plain-text limits of an accepted scope, for example that
wildcards do not cover hosts on private addresses. Show them on the review card
before approval. They never refuse a scope. For a Work scope candidate, send its
decoded `document_base64` here to get them.

The direct format is the Go launcher's two-field `engagement_name` plus
`machine_enforcement` document. It is a legacy compatibility input, not a new
chat approval. A reviewed operator document must also pass the existing human
RoE schema and have human targets and exclusions equal to the machine lists
after normalization. Its client and testing-window text must be nonempty, and
its dates must parse and be ordered. Its machine authorization intervals must
fall within those inclusive human dates in UTC; an interval may end exactly at
00:00 UTC on the following day because its end is exclusive. Both formats require machine target lists
of nonempty strings, at least one valid positive `authorized_windows` interval, valid
optional blackout intervals, and a policy that compiles without errors or
unenforced-field warnings. The new local flow rejects unsupported machine
fields rather than presenting them as enforceable. Existing `/roe/validate`
still validates the human import shape and retains its current response; it
does not establish that a machine RoE can execute.

The current policy hash describes compilation under this process's OpenShell
options. It does not prove that a sandbox exists or that its live policy matches.
The free-text `testing_window` is not reconciled with the machine intervals;
the operator review must display the machine intervals as the execution rule.
The planned one-sandbox public-web design will change that compiler contract
and needs its own live admission proof.
