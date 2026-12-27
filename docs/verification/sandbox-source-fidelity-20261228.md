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

The static Dockerfile check and diff check are recorded in the PR body. A full
image build and packaged-binary comparison are **pending** the shared build
slot. Before this PR becomes ready and before the RC uses the sandbox image:

1. Build the exact PR head through the shared slot with the release build
   arguments. Record the resulting image ID, platform, source commit and
   Dockerfile hash. Run `decepticon-sandbox-scanner --help` and
   `obscura --version` from that image.
2. Build or inspect both source builder stages from that same head and record
   SHA-256 of `/out/decepticon-sandbox-scanner` and `/out/obscura`. Verify that
   each byte hash equals the corresponding `/usr/local/bin` in the final
   image. Confirm the Obscura stage checked out the declared commit.
3. Repeat source and packaged-binary checks for the release candidate's
   amd64 and arm64 image digests. A local single-platform image is not proof
   of the other platform or of the published registry image.
4. If a prior image packaged a stale binary, retain its digest as diagnostic
   evidence and replace the candidate with a fresh image from the corrected
   source. Do not delete user workspaces, checkpoint stores or volumes to
   repair an image-provenance failure. Verify the replacement before promoting
   its immutable digest.

The two BuildKit cache mounts identified here are source-fidelity risks; this
document does not claim that a stale sandbox binary was observed in a released
image. Other downloaded tools and images need their own release qualification.
