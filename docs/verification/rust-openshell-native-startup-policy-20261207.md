# Rust OpenShell startup policy verification

The Rust engagement compiler now writes `landlock.compatibility` as
`hard_requirement` and selects process UID:GID `1000:1000`. These fields are in
the canonical policy hash. The sandbox name and binding change when upgrading
from the earlier Rust policy, so the resolver creates a new sandbox rather than
reusing an old one. It leaves the approved workspace and old sandbox intact.

OpenShell v0.1.11 applies Landlock and process settings only when a sandbox
starts. Its `hard_requirement` mode fails startup if Landlock cannot build or
enforce the filesystem rules. The Docker driver accepts numeric users when
both user and group are specified. The gateway reports the resolved UID:GID in
the `WorkloadIdentity` condition. Rust admission now requires that condition
to say `1000:1000` before it accepts a target sandbox. The existing effective
policy and loaded-revision checks also reject a missing or weaker Landlock or
process block. See the [v0.1.11 policy schema](https://docs.nvidia.com/openshell/v0.1.11/how-it-works/policies/schema)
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
  below the shared 10 GiB Cargo threshold.

## Remaining measurements

The current published sandbox image is stale. Prior live work found a
root-owned `/workspace` and missing managed startup script. A current-source
image must be built before a v0.1.11 sandbox can confirm `id -u`, the gateway
`WorkloadIdentity`, allowed workspace writes, denied outside writes, and
allowed and denied network destinations. The shared build coordinator requires
25 GiB free on Windows C: for a full image build. The measured free space
after the original checks was 20,037,484,544 bytes. The latest-main source
check occurred while C: remained below the 25 GiB full-image admission.
No final image build or live
policy claim is made here. The default Compose service still runs Python, and
this is not a v3.0.0 release.
