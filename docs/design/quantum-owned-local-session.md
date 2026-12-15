# Owned local Quantum session transport

Status: implementation design, 2026-12-15. Source baseline: Decepticon OSS `37498c82`; consumer: the separate Decepticon desktop app. Manul may later observe its verified status. This is an opt-in desktop contract. The existing Quantum API and `quantum_local` remain unowned observers until this contract is implemented and measured.

## User result

The Decepticon desktop host starts a pinned Rust Quantum server for one selected local workspace and can reopen its sessions without accepting a page from a different loopback process. A successful read proves the page came from the child generation the desktop started and matches the selected engagement and runtime namespace. It does not authorize a run, prove a finding, or complete the Python-to-Rust parity gate.

## Shapes

1. **Authenticated loopback pages.** The desktop generates a random per-child secret and passes it over a private inherited channel. The Rust server signs a bounded, canonical session response containing the fresh request nonce, engagement, runtime namespace, page offset, session rows and server generation. The desktop verifies the signature before parsing/displaying rows, while also checking that the child still owns the selected local port. A proxy cannot edit a signed page or substitute another server's page. This keeps the current Quantum HTTP server and the Rust CLI's scoped parsing.
2. **Dedicated inherited IPC.** The desktop passes two private handles and the server serves scoped session requests directly over them. Pipe ownership replaces HTTP authentication, but requires new Windows handle inheritance and a separate framed protocol beside the existing Quantum API.

Choose authenticated loopback pages for the first owned desktop route because the server already serves an Axum operator router and the existing CLI already validates bounded session metadata. The owned server can call `launch::config_with`, clone the resulting `ServerConfig.meta` store, then mount a custom route before passing the same configuration to `quantum_agent_api::serve`. This produces the signed page directly from the server's session store. It avoids signing a response obtained from another loopback endpoint. The regular `server` binary and its API remain unchanged.

## Contract and ownership

`OwnedSessionRequest` has a random nonce, limit and offset. Startup binds the server to one validated engagement and runtime namespace. `OwnedSessionPage` has protocol version, nonce, generation ID, exact scope, an ordered bounded list of typed thread summaries, next-offset hint and a MAC over canonical bytes. The proof secret belongs to the child generation and is never sent to an HTTP listener or renderer. The desktop owns the process handle, port, executable digest, workspace file identity and generation; the server owns the session store and page MAC; React receives only the verified projection and opaque generation. The API authentication token is separately derived from the proof secret.

The child must fail startup if its selected port is occupied. A replacement child gets a new generation and secret. A page from an old generation, a changed child executable or workspace, a dead child, a nonce mismatch, a wrong current or legacy runtime namespace, or a bad MAC fails before rendering. A live local proxy on the expected port is rejected by the desktop's port-owner check; a proxy on another port has no matching generation. Page verification and host generation checks are both required. A challenge on `/_decepticon/local/protocol`, a matching `/ok`, a PID field or a plain echoed nonce is insufficient.

No existing `/threads/search` response is labeled owned. Legacy Python sessions retain their source runtime and cannot be resumed in Rust from this read path. Read-only access grants and later run control grants are separate.

## Acceptance

- OSS tests use a real local Rust server and session store, then show that a forged page, changed scope, replayed nonce, changed generation, truncated or oversized body and wrong MAC are rejected. Verify the same scoped rows after a server restart with a new generation.
- Decepticon desktop native Windows acceptance starts the pinned server, reads one existing session, then rejects a port squatter, exited or replaced child, replaced or reparse-point workspace, stale response and wrong runtime namespace. It records the native target path and installer hash.
- Only after those checks may the desktop label a session page as owned. Transcript, findings, model disclosure, start, resume, cancel, browser, BloodHound and Ghidra each need separate provider and desktop acceptance.
