# Pinned Havoc image verification

The former #1558 draft pinned the archived upstream source to
`c84f7755a8b1c0f737576bdd3a0e982a296012f1`. Its exact-head hosted image
build compiled the teamserver, but no runtime command was measured. This
replacement applies the same pin to current main and adds a hosted image smoke
that runs the packaged binary's Cobra help as the image's non-root user with
network disabled and no published ports. The help command does not start a C2
server or use a default operator credential.

The optional `c2-havoc` Compose workload is still a documented future service,
and the image's default entrypoint and profile are outside this source-pinning
change. The CLI smoke does not qualify a teamserver, listener, or opscontrol
integration. Record the exact-head hosted result before calling this pin
verified. A local image build also remains subject to the shared C: build-slot
floor.

On 2026-12-18 the local build coordinator exited 75 before Docker ran: C: had
1.5 GiB free against 5 required; WSL had 758.7 GiB against 20 required.
`actionlint` v1.7.7 and `git diff --check` passed locally.
