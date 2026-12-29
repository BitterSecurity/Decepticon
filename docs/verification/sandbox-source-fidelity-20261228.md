# Sandbox image source fidelity, 2026-12-28

This task started from fetched `origin/main` `e9889d7e53a9a47df2026a2d357c14b8d7b8f66d`.
The sandbox image is one of the seven images required by
`scripts/release-candidate.sh` and the release workflow builds it on amd64
and arm64. The image packages two Rust binaries from separate build stages:
the pinned Obscura browser provider and the in-tree sandbox scanner.

## Root cause and change

[PR #2061](https://github.com/BitterSecurity/Decepticon/pull/2061) proved that
a shared BuildKit Cargo `target` cache can package a binary from another
worktree when copied source files have older modification times. The first
packaged Quantum checkpoint migrator omitted its new bridge checkpoints;
the source tree and unit tests alone did not reveal the stale executable.
Its fix kept registry and Git downloads cached while removing the shared
compiled-target cache.

`containers/sandbox.Dockerfile` had the same compiled-target boundary at
`obscura-target` and `sandbox-scanner-target`. The Obscura stage fetches an
exact commit and uses `--locked`; the scanner stage copies the current source
and lockfile. Both then installed a binary from `/build/target/release`.
This PR removes only those two target cache mounts. `/build/target` now belongs
to each source-specific Docker layer. Registry download caches, exact Obscura
commit verification, locked builds, install paths and runtime contents remain
as before.

## Qualification and recovery gate

The current CI sandbox image lane builds the final image, then exports only
the Obscura and scanner binaries from their builder stages. It compares their
bytes with the corresponding binaries copied out of the final image, records
both SHA-256 values, image ID, platform and checkout commit, and runs both
packaged commands without network or write access. The Obscura builder checks
out the declared commit before compiling. The integrated source head was built and the comparisons and restricted
packaged commands passed on the hosted linux/amd64 job. A successful Dockerfile
syntax check alone is not a full build.

Before the RC uses the sandbox image:

1. Confirm this PR's exact-head hosted image build, byte comparisons and
   packaged-binary smoke succeed, then merge the reviewed source change.
2. Repeat source and packaged-binary checks for the release candidate's
   amd64 and arm64 image digests. A local single-platform image is not proof
   of the other platform or of the published registry image.
3. If a prior image packaged a stale binary, retain its digest as diagnostic
   evidence and replace the candidate with a fresh image from the corrected
   source. Do not delete user workspaces, checkpoint stores or volumes to
   repair an image-provenance failure. Verify the replacement before promoting
   its immutable digest.

The two BuildKit cache mounts identified here are source-fidelity risks; this
document does not claim that a stale sandbox binary was observed in a released
image. Other downloaded tools and images need their own release qualification.

### 2026-12-29 KST main integration

Main's scanner moved to `sandbox/tools/scanner`. The merge retained that path
and removed the two compiled-target cache mounts; the registry caches remain.
Local `docker build --check -f containers/sandbox.Dockerfile .` reported no
warnings, the CI image path test passed 8/8 with 897 subtests, and the
changelog sync check found no pending entries. The root filesystem had about
1 GiB free, so no local full sandbox image build or binary execution is
claimed. The hosted image and binary proof for integrated HEAD
`8b0720b4219101de8035e8e82ae44fdff5130c5e` succeeded in
[Docker build (sandbox)](https://github.com/BitterSecurity/Decepticon/actions/runs/52523122543/job/162497471361)
on 2026-12-29. Its CI job compared the two exported builder binaries to
those in the final image with `cmp`, ran packaged commands in a restricted
container, and recorded image `sha256:a4dcec817e3d9456a0cedfff9ad7034945c238b8ef21ad519b1466fa6448ee50`
for `linux/amd64`. The final Obscura binary SHA-256 was
`e7ec3ca5fb68d0d88c3fff72e14502ef30f560188027697f5cb8fe8d0b0076d4`;
the scanner binary SHA-256 was
`a9d5d2282eb9d09f5e4746c3d202af20357ff2c001f237edbcbb9ada03f8e8a1`.
All 42 final-head checks succeeded with one intentional skip. This qualifies
the PR source commit on amd64; the RC published images on both architectures
still require their own digest-bound proof.
