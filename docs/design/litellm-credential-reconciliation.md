# Subscription credential reconciliation for LiteLLM

Status: design for #1404, based on the non-root identity contract in PR #1409.
This is an implementation sketch, not a claim that token refresh is durable.

## Failure and required invariant

The selected Claude or Codex CLI credential is currently mounted as one file.
Docker keeps that file's old inode after the host CLI replaces it. The proxy's
atomic rename over the mounted file fails with `EBUSY`; its in-memory cache then
claims the new token until the container restarts. A correct refresh must be
durable before the handler reports success, and a later host login must become
the selected credential without mounting either CLI configuration directory.

The host CLI does not participate in Decepticon locking. Consequently the
proxy cannot safely overwrite the host CLI file with a compare-and-swap
promise. The host file is the external authority. A host file change wins over
any proxy refresh derived from its previous contents.
If a provider invalidates an old refresh token when LiteLLM rotates it, the
host CLI may need a new login before it can refresh independently. The proxy
cannot guarantee both writers stay synchronized without a CLI-supported
conditional-write protocol.

## Two possible shapes

1. A host credential broker owns each selected CLI path and offers narrow
   read and conditional write RPCs to LiteLLM. Reopening the host path on
   every read detects replacement. A broker still cannot make a conditional
   overwrite atomic against an uncooperative host CLI writer. Its cross-host
   transport also needs authentication and a reachable endpoint from Docker
   Desktop and rootless Podman.
2. A host mirror publishes one selected source credential into a private
   Decepticon directory. LiteLLM reads that directory through a read-only
   directory mount and writes its own refresh overlay through a second private
   directory mount. Neither writer replaces the other writer's file. The host
   mirror detects CLI replacements by reopening the original path. This shape
   uses local file operations on Linux and Windows Docker paths and keeps the
   proxy's credential state within its own mounted directories.

Use shape 2. The launcher owns source selection and the host mirror's lifecycle.
LiteLLM owns only its refresh overlay. The host CLI remains owner of its file.
The mirror must be disclosed during subscription onboarding because it creates
a private copy of the selected credential under `DECEPTICON_HOME`.

## File contract and ordering

- The launcher admits an absolute regular Claude or Codex source file and
  creates per-stack, per-provider source and overlay directories under
  `DECEPTICON_HOME` with private host permissions. Only those directories are
  mounted into LiteLLM; the CLI parents are never mounted.
- A long-running host process opens the selected source pathname on each poll,
  computes a digest of the complete bytes, and atomically publishes one
  envelope containing the digest and parsed JSON payload. An absent source publishes a
  missing state. It never logs token bytes. The initial publication completes
  before Compose starts. A heartbeat lets the handler reject stale mirror
  state when the host process stops.
- An overlay envelope contains the source digest on which it was based, a
  monotonic overlay revision, and the refreshed credential. The handler uses
  it only while its source digest matches the current source envelope.
  Otherwise the host source wins and the old overlay is ignored.
- A per-provider lock serializes refresh across LiteLLM workers. Under the
  lock, the handler rechecks source and overlay before calling the provider.
  Before calling the provider, it durably writes a pending transaction marker
  for the source digest. Before atomically publishing a provider response, it
  checks the source and overlay again.
  A host change or another committed refresh causes the handler to discard
  its response and reload the winning credential. Failure to sync and publish
  an overlay is an authentication error; the handler must not report the
  rotated token as a successful durable refresh. A matching pending marker
  makes subsequent reads fail closed, including after proxy restart, because
  the provider may have rotated its refresh token before persistence failed.
  A later host publication with changed credential bytes changes the digest
  and clears that uncertainty.
- A restarted proxy reads the source, pending marker, and overlay envelopes afresh. A missing
  source, stale heartbeat, malformed envelope, or mismatched generation fails
  closed with a re-login or mirror diagnostic. No token bytes appear in the
  diagnostic.

The source and overlay schema must be versioned. The Python service is the
current consumer; the Rust Quantum runtime must use the same selected model
proxy and must not introduce a second credential owner. A later Rust host
service may implement the mirror contract without changing the on-disk schema.

## Evidence needed before review readiness

- Linux and Windows-path isolated fake-file tests for atomic host replacement,
  proxy refresh then restart, source change during refresh, two concurrent
  refreshes, missing source, stopped mirror, and failed overlay sync.
- Container tests with the actual UID from PR #1409 and both selected provider
  paths, confirming the mounted directories contain only the admitted source
  and overlay state. A normal host CLI re-login must be visible in the running
  container without a Compose restart.
- Real LiteLLM handler tests with fake provider responses, then an admitted
  desktop flow. No provider credential is required for the fake replay.
