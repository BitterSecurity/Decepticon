# Quantum local protocol metadata

The Rust Quantum server exposes `GET /_decepticon/local/protocol` for local
clients that need to choose a compatible read-only adapter. Schema version 1
returns the runtime name `quantum-rust` and the implemented operator endpoints:
`role-purpose`, `roe-validate`, and `bundle-inventory`. These values describe this server's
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
