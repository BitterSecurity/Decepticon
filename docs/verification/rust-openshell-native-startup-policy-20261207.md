# Rust OpenShell startup policy verification

The Rust engagement compiler now writes `landlock.compatibility` as
`hard_requirement` and selects process UID:GID `1000:1000`. These fields are in
the canonical policy hash. The sandbox name and binding change when upgrading
from the earlier Rust policy, so the resolver creates a new sandbox rather than
reusing an old one. It leaves the approved workspace and old sandbox intact.

OpenShell v0.1.11 applies Landlock and process settings only when a sandbox
starts. Its `hard_requirement` mode fails startup if Landlock cannot build or
enforce the filesystem rules. The Docker driver accepts numeric users when
both user and group are specified. When a gateway reports a
`WorkloadIdentity` condition, Rust admission requires an exact `1000:1000`
match. Stock v0.1.12 Docker status omitted that condition in the live test
below. Only an exactly matched v0.1.12 Docker gateway and driver may use the
requested process identity from the sandbox specification as evidence;
unknown versions, missing specifications and mismatches fail closed. The
effective-policy and loaded-revision checks still reject a missing or weaker
Landlock or process block. See the [v0.1.11 policy schema](https://docs.nvidia.com/openshell/v0.1.11/how-it-works/policies/schema)
and [startup policy behavior](https://docs.nvidia.com/openshell/v0.1.11/how-it-works/policies/manage-policies).

The sandbox Dockerfile already makes `/workspace` writable with mode `1777`.
Its entrypoint now skips the legacy recursive `chmod` for the nonroot
OpenShell workload, sets `HOME=/workspace`, and uses `umask 0022`. The default
Python Compose service keeps its root-run entrypoint path and `umask 0000`.

## Local checks

- `cargo +1.100 test --locked -p decepticon-quantum-runtime --lib` passed 292
  tests with one Docker-dependent test ignored. The focused `sandbox::` run
  passed 26 tests before the final binding test was added.
- `cargo +1.100 clippy --locked -p decepticon-quantum-runtime --lib --bins -- -D warnings`
  passed.
- `cargo +1.100 fmt --all -- --check`, the entrypoint `bash -n` check, and
  `git diff --check` passed.
- A host-side nonroot entrypoint run printed `uid=1000 home=/workspace
  umask=0022`. It did not run inside OpenShell.
- The OpenShell 0.1.11 release CLI archive matched its published SHA-256
  manifest. `openshell policy lint` accepted a JSON policy built from the
  Python-recorded fixture plus the two new Rust startup fields. Offline lint
  does not check the image, gateway, or driver.
- After merging `main` at `3022d2c2dfad7deade7fd0ce8f24fb1974d7a92b`,
  the entrypoint `bash -n`, Rust format check, and `git diff --check` passed.
  This was a source check; the Rust tests and Clippy above predate that merge.
- After merging current `main` at `77981e7c69e4e3053ce9b133a8b725de4d3cc079`,
  Rust format, entrypoint syntax, and diff checks passed. Cargo tests and
  Clippy on the combined source remain pending because C: was about 7.4 GiB,
  below the then-current shared Cargo threshold.

## Earlier image gate

The published sandbox image was stale: prior live work found a root-owned
`/workspace` and missing managed startup script. At this stage, a
current-source image was needed to measure the actual UID, workspace writes
and outside-write denial. The shared build coordinator requires 5 GiB free
on Windows C: for Cargo and full image builds, as requested by the user on
2026-12-08.
The earlier measured free space was 20,037,484,544 bytes under the previous
25 GiB full-image threshold. Current C: measured 4.92 GiB after merging
main through PR #1308, below the new 5 GiB threshold. No final image
build or live policy claim was made at that stage. The default Compose service still runs Python, and
this is not a v3.0.0 release.

- On current main `75e3f1ddf7b928fa3d05ddd511999d7600badfc8`, a clean
  verification worktree merged this PR branch without rewriting it. Only
  `CHAGELOG.md` conflicted; both entries were retained. Rustfmt, entrypoint
  shell syntax, and `git diff --check` pass. Source review found a fail-open
  helper path when the compiled policy lacks `process`; the candidate now
  rejects that state and tests it directly. Cargo and Clippy were pending
  at that point because C: was 4.92 GiB free.

- On source head `8262e707`, the actual entrypoint ran locally under UID:GID
  1000:1000 with `SANDBOX_DAEMON=0` and printed `uid=1000 gid=1000
  home=/workspace umask=0022`. This checks host entrypoint behavior only; it
  does not measure the final image or kernel Landlock enforcement.

## Current-source Rust verification

- The focused missing/root workload-identity regression passed 1/1 on code
  head `8262e707`. The broader `sandbox::` suite passed 27/27.
- The serial library suite passed 368 tests with six existing tests
  explicitly ignored. `cargo +1.100 clippy --locked -p
  decepticon-quantum-runtime --lib --bins -- -D warnings` passed in 1m 37s.
  All Cargo commands used the shared build coordinator and a RAM target.
- Later PR commits only updated this evidence; the Rust source, lockfile,
  and sandbox entrypoint are unchanged. C: fell to 5,313,736,704 bytes
  after Clippy, below the 5 GiB admission. The final image and live
  OpenShell policy measurements remain open.

## OpenShell v0.1.12 follow-up (2026-12-12)

The current stable upstream release is v0.1.12 (tag commit
`2b9b535669d7348d109ca3193a8114eb30d53435`, published 2026-12-08).
The gateway, supervisor and sandbox `0.1.12` image manifests were available.
This branch aligns those images with the Rust SDK tag. Upstream changed
application-ingress route reports and requires the gateway and supervisor to
be upgraded together. It also fixed Landlock best-effort failure reporting and
seccomp startup behavior. This is a source update, not a live admission result;
the Cargo lock refresh completed with six OpenShell crates moved to the
release commit; locked offline metadata, Rustfmt and diff checks passed.
After merging Decepticon main `88f75014`, a current-head focused
`scripts/dev-rust.sh --focused +1.100 check --locked --lib` completed in 2m 00s
with the public Quantum Agent/Harness packages and OpenShell SDK at the
v0.1.12 commit. It used the shared Cargo target and two build jobs. The
Compose file also passed `docker compose -f docker-compose.yml config --quiet`
using a temporary `.env.example` symlink, which was removed after rendering.

The queued `sandbox::` test was refused before compilation (exit 75): C: had
3.8 GiB free against the user-set 5 GiB admission after another shared Windows
build. The updated image and live allowed/denied workload checks are still
pending. Historical v0.1.11 measurements above remain historical evidence.

Source: https://github.com/ai-openshell/openshell/releases/tag/v0.1.12

## Latest main and official CLI check (2026-12-13)

Merged `main` at `de17a47c` into the task branch as `f4da3cb1` without
rewriting history. The merge incorporated the independently verified Windows
credential fallback from PR #1320; no Rust or OpenShell policy source changed.
The current branch passed `cargo +1.100 fmt --all -- --check`, entrypoint
`bash -n`, `git diff --check`, and the focused `sandbox::` Rust library suite
(27 passed, 0 failed) through the shared build slot. Before the merge, the
same v0.1.12 source also passed 27/27 focused tests after a 7m 05s cold build
using the repository's shared Cargo target.

The official `openshell-x86_64-unknown-linux-musl.tar.gz` v0.1.12 CLI
matched its published SHA-256
`c7a405a031cd2900d04a6489980a01653b6adac003b821dba0d5cc0e46240b5d`.
`openshell 0.1.12 policy lint` accepted a JSON policy made from the recorded
`simple_host` fixture with `landlock.compatibility=hard_requirement` and
`process.run_as_user/run_as_group=1000`. The CLI states this offline check
does not verify gateway providers, images, drivers, or external middleware.
The current branch also passed the full locked library suite: 384 passed,
0 failed, 6 existing environment-dependent ignores, in 3.06s of test
execution after reuse of the shared target. `cargo +1.100 clippy --locked -p
decepticon-quantum-runtime --lib --bins -- -D warnings` passed in 39.87s
through the shared build slot. The final Decepticon sandbox image and live
OpenShell admission remain unmeasured; the offline lint and Rust tests do not
establish either property.

## Live OpenShell fixture on v0.1.12 (2026-12-13)

After merging `main` at `f51d7a89` into this branch, the focused `sandbox::`
suite passed 27/27 tests through `scripts/dev-rust.sh`. The official v0.1.12
gateway started in an isolated Compose project. Its health endpoint returned
HTTP 200, and the version-matched CLI connected through a local bridge. The
test sandbox used a small Debian fixture image with a numeric `1000:1000`
user. It did not use the Decepticon production sandbox image.

The gateway accepted the linted policy and reported a loaded policy version
of 2. The effective policy contained `landlock.compatibility=hard_requirement`
and `process.run_as_user/run_as_group=1000`. Inside the sandbox, `id` returned
UID:GID `1000:1000`. Writes to `/workspace` and `/tmp` succeeded. A write to
`/dev/shm` failed even though that directory had mode `1777`. A local HTTP
service accepted connections on both test ports from the host. Inside the
sandbox, a Bash TCP connection to policy-allowed `host.docker.internal:18081`
succeeded and a connection to unlisted port `18082` failed. These are observed
filesystem and network effects of this fixture, not proof of every production
image path or target rule.

The same live sandbox reached `Ready`, but `openshell sandbox get --output json`
reported only `Ready` and `ConfigurationReady` conditions. It did not report
`WorkloadIdentity`. `verify_workload_identity` requires that condition with
`reason=DriverResolved` and the expected UID:GID. Rust admission therefore
rejects this Docker-driver status. OpenShell v0.1.12 source reports the
resolved-identity condition only when a driver supplies `resolved_identity`;
the tested Docker driver did not supply it. In the v0.1.12 Docker driver,
`resolve_docker_identity_from_accounts` resolves the policy selectors and the
container creation request sets `user` to the resolved UID:GID. Its
`driver_status_from_summary` constructs a status with
`resolved_identity=None`, and the gateway creates `WorkloadIdentity` only for
a populated `resolved_identity`. See the [Docker identity and container
creation source](https://github.com/ai-openshell/openshell/blob/v0.1.12/crates/openshell-driver-docker/src/lib.rs)
and [gateway status conversion](https://github.com/ai-openshell/openshell/blob/v0.1.12/crates/openshell-server/src/compute/mod.rs).
A shell `id` result is not a trusted replacement for the gateway condition.

The production image, Rust admission against a production sandbox, and the
CLI/TUI flow remain unverified. The local fixture containers and temporary
gateway state were removed after measurement.

## Stock Docker driver policy evidence (2026-12-13)

The tagged v0.1.12 Docker driver applies the policy's numeric UID:GID when
creating the container, while its status conversion omits the resolved
identity. The proposed Rust correction keeps strict matching when a
`WorkloadIdentity` condition is present. If it is absent, admission accepts
only an authenticated gateway that reports exactly one Docker driver with
gateway and driver version `0.1.12`, and requires the sandbox creation
specification's process identity to match the compiled nonroot policy both
before and after the loaded policy acknowledgement. All existing binding,
Ready, effective policy, loaded hash, and runtime generation checks remain.
An unknown driver/version, missing specification, changed process identity,
or malformed reported condition still fails closed. This trusts OpenShell's
native policy and Docker creation contract; it does not independently attest
the running UID from the gateway. The earlier sandbox `id` observation is
test evidence only. Current-source Rust tests and a benign live admission
must pass before the PR can leave draft.

## Isolated v0.1.12 gateway and fixture (2026-12-13)

The official v0.1.12 CLI archive again matched its published SHA-256
`c7a405a031cd2900d04a6489980a01653b6adac003b821dba0d5cc0e46240b5d`.
An isolated Compose gateway with the official `0.1.12` image used a task-owned
data directory, loopback-only listeners and no product stack. A first attempt used a long data path;
the Docker driver's Unix socket exceeded `SUN_LEN` and the gateway restarted.
Moving only this disposable fixture to `/tmp/dcpt1270` let it start. Its
health endpoint returned HTTP 200. The local development gateway's `gateway info` reported
gateway `0.1.12` and exactly one Docker compute driver at `0.1.12`, matching
the narrow Rust fallback gate.

A disposable `debian:bookworm-slim` sandbox with an explicit nonroot policy,
Landlock `hard_requirement`, a binding label and read-only root reached Ready.
The gateway reported policy version 1 loaded, no `WorkloadIdentity` condition,
and the expected binding label. A CLI command inside the sandbox returned
UID:GID 1000:1000; `/tmp` writing worked and `/dev/shm` writing was denied.
The first policy lacked read access for `/bin/sleep` and failed startup;
the corrected fixture allowed root read access while keeping writes narrow.
These observations exercise the stock Docker driver. At this point the Rust
`verify_live_runtime` RPC test and final Decepticon sandbox image were still
pending. The gateway and fixture will be removed after those checks.

The new ignored Rust test
`sandbox::admission::tests::stock_docker_gateway_admits_loaded_nonroot_policy`
then passed 1/1 on this exact gateway and sandbox. It used the runtime's
`verify_live_runtime` method against live gRPC reads, checked the reported
gateway/driver version pair, verified that `WorkloadIdentity` was absent,
confirmed the requested UID:GID and effective Landlock setting, and accepted
the loaded policy and binding. This is the first live admission result for
the stock v0.1.12 Docker fallback. At this stage it did not exercise the
final Decepticon sandbox image or CLI/TUI.

On the same source, the locked serial all-targets Rust suite passed with
**396 library tests, 0 failures and 10 ignored**, plus six checkpoint-audit,
two reference-hydration, four time-window and two operator-API tests. The
server binary test target compiled successfully. The first all-targets
Clippy run found an eight-argument internal verification helper. Its
workspace, binding, policy, and evidence fields now travel together in an
`IdentityContext`; the public verifier signature and security checks are
unchanged. The locked serial all-targets suite passed again on this
correction with **396 library tests, 0 failures and 10 ignored**, and
all-targets Clippy then passed with `-D warnings`. The current-source
Decepticon sandbox image was built and exercised afterward, as recorded below.
After merging current main `4c93349f2cca8f9a777b32faa9ae2641f492bde2`,
the locked serial all-targets Rust suite passed again with 413 library cases
including 10 ignored, plus binary and integration targets. All-targets Clippy
passed with `-D warnings` on that combined source.

The current-source `containers/sandbox.Dockerfile` completed all build stages
after the main #1285 integration. The first default Docker export was
cancelled by BuildKit during compressed layer export (`context canceled`),
so it produced no image. A cache-backed retry using the Docker image
exporter with zstd level 1 finished and loaded local image
`sha256:08b514fa05993235b6ce508182277b4d390d93ea818d9e56cadce119f22dcc66`
(inspect size 1,306,214,906 bytes). Python isolated imports of the sandbox
server, web and browser modules passed from that image. The image itself
keeps the legacy root default; the OpenShell compiled process policy
selects the workload's numeric UID:GID.

The official v0.1.12 CLI created a disposable sandbox from this exact image
against the isolated loopback gateway. An initial `id` as the canonical
create command produced a `Completed` sandbox, which was deleted. Recreating
it with the image's long-running default reached `Ready`, loaded policy
version 1, retained the expected binding label, and reported no
`WorkloadIdentity` condition. `sandbox exec` returned UID:GID 1000:1000,
imported `decepticon_sandbox.server.managed_start`, wrote beneath
`/workspace`, and received `Permission denied` for `/dev/shm`. This tests
the current Decepticon sandbox image and native policy effect. The ignored
Rust admission test against this final image passed **1/1** against the same
Ready sandbox, gateway and binding. The live gateway was the official
OpenShell v0.1.12 stock Docker driver. The test verified the exact driver
fallback, requested UID:GID, effective hard Landlock policy, loaded revision
and binding. It finished in 0.19 seconds with no failures. This establishes
policy admission for the final image; the broader Decepticon CLI/TUI parity
gate remains separate from this PR.
