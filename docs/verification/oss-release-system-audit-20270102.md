# OSS release system audit — 2027-01-02 UTC

This audit compares the published v3.0.0 release, the source pipeline, and the public installers. It distinguishes successful publication from an installed-product qualification. The checked source baseline is `552d33d9f22a3839cfebe8b8fdd4892e53337c72` on `main`; the v3.0.0 release source is `d2623425816afd98e1b57d1af7d80e6bf6562627`.

## Product and distribution path

1. A reviewed main commit is tagged. The tag-triggered `release.yml` builds three Python distributions, six launcher binaries and eight versioned GHCR images. It records checksums, image digests, signatures and SBOMs in a draft.
2. A separate dispatch verifies the selected candidate and publishes PyPI, retags `:latest`, then undrafts the GitHub Release. [Candidate run](https://github.com/BitterSecurity/Decepticon/actions/runs/53173931902) and [publication run](https://github.com/BitterSecurity/Decepticon/actions/runs/53180830809) succeeded for v3.0.0.
3. The eight `3.0.0` GHCR images and the three PyPI 3.0.0 distributions are published. `decepticon-langgraph` and `decepticon-web` have no 3.0.0 image and remain v2-only. The versioned Compose file starts `decepticon-quantum-agent` and executes `decepticon-quantum-server` under the compatibility service name `langgraph`.
4. `:stable` remains on v2.2.2, and the protected decision is `hold`. The intended seven-day floor starts at [v3.0.0 publication](https://github.com/BitterSecurity/Decepticon/releases/tag/v3.0.0) on 2027-01-01 18:32 UTC. No change here promotes v3.0.0.

## Findings and root causes

| Priority | Finding | Root cause and effect | Correction |
| --- | --- | --- | --- |
| High | Stable did not mean the same version for every consumer. | GHCR checked the reviewed decision; Go launcher and Unix installer chose by age and silently fell back to latest. A hold could leave the tag on v2 while offering v3 to stable users. | Use the protected exact-version decision for all selectors; fail closed on missing, invalid, draft or unsoaked approval. Promotion mirrors that exact version. |
| High | The public installer endpoint lagged the OSS source. | On this date `/install` and `/install.ps1` returned SHA-256 `3c504628...` and `30c41f1e...`, while the raw OSS main scripts returned `59c001cf...` and `f82e1d49...`. The old public scripts do not contain the 2.3.0+ Sigstore bundle verification. Independent pinned source and live-byte checks proved byte identity to an older pin, not suitability for the current release. | Advance the landing project's reviewed immutable installer pin and require its source to contain the latest release commit. Verify the production endpoints after deployment. |
| High | Existing v2 users can enter an unqualified v3 in-place install/update. | v3.0.0 is explicitly new-install only; its checkpoint import failed release QA. The old v2.2.2 launcher already deployed cannot be patched by changing current source, and [PR #2480](https://github.com/BitterSecurity/Decepticon/pull/2480) correctly states this limit. Installers had no early home-version guard. | Reject v3 installation over v2 or unknown homes before writing; merge and qualify the major-version update guard separately. Retain the user warning until old v2 launchers are no longer offered v3 as a normal update. |
| Medium | Windows installation ignored the stable channel. | PowerShell resolved only GitHub `/releases/latest`; Unix accepted `CHANNEL=stable`. Neither installer reliably preserved a fresh install's channel after onboarding. | Implement the same reviewed selection on Windows and carry the install-time channel into the first `.env` write. |
| Medium | Published artifact checks and product smoke are different gates. | Release qualification checks candidate identity, image tags, checksums and a LiteLLM fixture. The [release notes](https://github.com/BitterSecurity/Decepticon/releases/tag/v3.0.0) record that downloaded-image end-to-end smoke could not finish in the Cloud QA instance. | Keep an installed candidate stack and same-volume restart as an explicit human release gate; record a skip or environment limit as such. Do not describe a successful publication job as a full product smoke test. |
| Medium | Image inventories are repeated. | `release.yml`, `release-candidate.sh`, `promote-stable.yml`, Compose and candidate qualification each contain an image list. A new Rust-side service can be published yet omitted from one channel; OpenShell gateway was absent from an earlier local promotion workflow revision. | Check the lists for exact equality in CI or generate them from one release inventory. Preserve per-platform rules and digest verification. |
| Medium | The post-v3 development version base is partly stale. | `VERSION` says 3.0.0 while Python/Rust/Compose development defaults still contain 2.2.2. `tests/test_dev_version_sources.py` flags this; a separate post-release version sync is required by `RELEASE.md`. | Complete a reviewed dev-version sync without changing immutable v3.0.0 artifacts. Coordinate with [PR #2493](https://github.com/BitterSecurity/Decepticon/pull/2493). |

## External guidance applied

- [GitHub secure use](https://docs.github.com/en/actions/reference/security/secure-use): scope `GITHUB_TOKEN` by job and pin third-party Actions. The release workflow already pins Actions and uses job-specific permissions for PyPI and publication; changes should keep those boundaries.
- [GitHub deployment reviews](https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/review-deployments): retain protected environments and human review for publication. A merged code PR is not a release approval.
- [GitHub Releases](https://docs.github.com/en/repositories/releasing-projects-on-github/managing-releases-in-a-repository) and [Semantic Versioning](https://semver.org/spec/v2.0.0.html): keep versioned tags/artifacts immutable, classify breaking upgrade behavior as incompatible, and use a new version for corrections.
- [Docker tag and label guidance](https://docs.docker.com/build/ci/github-actions/manage-tags-labels/): moving tags are channels, while immutable version tags and recorded digests identify the candidate actually tested. Every service in a stack must resolve to the same approved version.

## Remaining qualification before a v3 stable promotion

- The seven-day floor and a reviewed stable approval on protected main.
- A tested v2-to-v3 upgrade or a channel policy that makes the new-install-only boundary safe for existing users. A v3 source change alone cannot change installed v2.2.2 launchers.
- Installed v3 candidate smoke using downloaded binaries and the exact released image digests, including Rust agent health, TUI connection, stop/restart and saved conversation recovery on supported platforms. The v3 release notes state the current limit.
- Production installer bytes equal a reviewed source containing current release safeguards, with the landing source pin, public endpoint, and integrity monitor aligned.

## Follow-up: saved Rust runs across graph revisions

At 08:19 UTC, protected `main` had advanced to `58841b866fea9f7dd611f68c36f51eac1bcaf309`. Its Work graph pin is `a96163c5f63699e9d85a3778ccbd281d4fdc6bd4fd905b2d1b898b3703b39023`; the published v3.0.0 tag has `cfd0890e4101579c9908c8b00e7ce9c579158766beadfee80157560f9d0c6aa1`. `SupportedWorkGraph::resolve` accepts only the current exact pin, so a later image built from this main could reject a saved v3.0.0 run with `UnsupportedGraphRevision`. This is separate from the development-version metadata sync: that sync preserves whichever graph pin is on its base. Before a new v3 release, qualify old saved-run resume or provide an explicit supported migration and rollback path; do not count a same-version restart as cross-version compatibility evidence.
