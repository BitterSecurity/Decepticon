# Release policy and process

This is the canonical **OSS** release policy. Production/SaaS deployments have
independent identifiers and must not bump the OSS version. Maintainers choose
versions; merging a PR does not automatically create a release.

## 1. Choose the version by user impact

Follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Start from the
newest published final version and use the highest-impact change in the candidate.
Commit prefixes and the number of changed files do not decide the version.

| Change | Version | Examples |
| --- | --- | --- |
| Incompatible supported interface or upgrade | **Major**: `(X+1).0.0` | Remove/rename supported CLI flags, API/MCP tools or SDK contracts; incompatible persisted state/plugin contracts; require destructive data migration or remove a supported platform. |
| New capability preserving supported usage | **Minor**: `X.(Y+1).0` | New commands, optional integrations, agent/workflow capabilities, or a substantial additive interactive CLI experience. |
| Compatible correction to existing behavior | **Patch**: `X.Y.(Z+1)` | Resume/startup fixes, detection correctness, compatible security fixes, dependency updates or performance fixes without a new capability. |
| Documentation, tests, CI or internal refactoring with no shipped behavior change | **No release by itself** | Merge and record under Unreleased; include with the next justified product release. A packaging/installer defect affecting users can justify a Patch. |

- A breaking security fix is still Major unless compatibility is retained. Explain
  the migration and urgency; do not silently redefine supported behavior in a Patch.
- Restoring documented behavior is normally Patch. If previously supported usage
  must stop working, document why and classify the compatibility change explicitly.
- Experimental interfaces must be explicitly marked experimental before release;
  this exception does not make the entire OSS product exempt from compatibility.
- Example: `1.4.4` → `1.5.0` adds the interactive CLI experience and workflow/client
  capabilities; a compatible startup correction after `1.5.0` would be `1.5.1`.
- Do not release after every PR or on a fixed calendar merely to increment a
  number. Ship a coherent, verified set; expedite verified security/startup/data
  integrity fixes. A release-blocking regression stops publication.

Tags are `vMAJOR.MINOR.PATCH`; previews use `vX.Y.Z-rc.N` starting at `rc.1`.
Use previews for broad interface/migration changes needing user trials. The final
must pass the same gates; a preview is not permission to skip verification.

## 2. Version source and immutable artifacts

The root `VERSION` file records the latest published final version and is the
dev-version base: source fields carry `<base>.dev0` (Python) or `<base>-dev`
(Rust and terminal UI), so unstamped builds report e.g. `3.0.0-dev`, never a
bare `0.0.0`. The git tag supplies the exact build-time version for releases
and stamps over the dev fields; do not make unrelated version-bump commits.
After a final release is published, open one sync PR. Update `VERSION`, then
run `python3 scripts/maintenance/dev_versions.py --write` to update every dev
source field and the raw Cargo inventory digests (the
`tests/test_dev_version_sources.py` sync test fails until they agree, and the
readiness report flags a stale base). The three PyPI packages
(`decepticon-core`, `decepticon`, `decepticon-sdk`) ship in lockstep with the OSS
launcher and versioned images; sibling dependency pins are stamped by CI.
The updater stages every file before replacing any of them and restores prior
files after a handled write error. If the process is interrupted, inspect the
`.dev-version-sync-*` directory's `previous/` files before retrying.
The Rust Work graph contract validates raw Cargo file digests but normalizes
the local package version when computing its compatibility revision. A
metadata-only post-release sync must retain its base graph pin. Changes to
dependencies or graph behavior can still change the pin and require explicit
saved-run compatibility review.

From 2.3.0 on, publication also requires the keyless Sigstore bundles
`checksums.txt.bundle`, `config-checksums.txt.bundle`, and
`agent-skill-checksums.txt.bundle` on the release. The installer refuses a
2.3.0+ tag that does not publish them. Do not tag 2.3.0 until those signing
steps have succeeded on the candidate.

Select an exact merged `main` SHA and record it. A tag is immutable: never delete,
move or reuse it, and never overwrite a published version's binaries, packages or
versioned image contents. Code corrections require a new PR and version. A retry
of an incomplete build must use the original tag/SHA, before final publication;
existing PyPI files remain immutable.

## 3. Required gates before publication

Use the [read-only readiness report](.github/workflows/readiness.yml) or
run `python3 scripts/maintenance/readiness.py` with an authenticated GitHub
CLI. Review the latest successful run's summary and check its SHA. A green
report job means the snapshot was collected, **not** that release gates passed.
For each listed security correction, record affected releases, applicability
to the candidate, fix or backport SHA, verification evidence, and the first
published version containing it. Ancestry alone cannot prove any of these.
Keep sensitive incident details in the private advisory.

For a state migration, independently test historical and new sessions, the
database and workspace files, an interrupted restore and rollback. Unknown
ownership or unavailable history must be explicitly unsupported, not counted
as recovered. For credential changes, verify least privilege, revocation,
failed persistence and restart without logging sensitive data. Explicit
provider refusals must stop processing without retries or fallback.

The release owner records the candidate version, full SHA, included PRs, version
rationale, upgrade notes and evidence. An authorization to merge is not itself an
authorization to publish; follow the user's or maintainer's actual release scope.

1. **Review and integration.** Included PRs are reviewed and merged. No unresolved
   blocker affecting this candidate's security, startup, data integrity or supported
   core workflows. Unrelated backlog may remain with explicit disposition; do not
   claim all security findings or all feature work are solved. The owned worktree
   is clean and the candidate tree matches the tested tree. Review/test any delta.
2. **CI.** Required CI/security jobs pass for the final source. Exercise affected
   Python, CLI, launcher, Compose and architecture boundaries. Use the full
   relevant suites; capture expected skips separately. A cancelled, timed-out or
   skipped job is not an executed test. Resolve new actionable scanner findings;
   a justified false positive needs a documented boundary and evidence, not a
   disabled rule. Do not waive a failing required check to publish.
   Run `gh workflow run ci.yml --ref main` for a full candidate source check,
   then confirm the completed run's `head_sha` equals the selected merged SHA.
   This manual run selects every path-gated CI lane, including image builds and
   platform qualifications. A normal `main` push can skip untouched lanes; its
   green aggregate alone is not full candidate qualification. The source CI
   builds local test images and does not qualify published image digests or an
   installed upgrade; check those release gates separately.
3. **Actual local product.** Test launcher → engagement → service startup →
   interactive CLI on a separate installation. When releasing from WSL, run it
   directly in WSL. Use separate `DECEPTICON_HOME`, Compose project/stack names,
   ports and synthetic database credentials. Never delete/reset a user's volumes
   or modify their installation to obtain a passing result. Use `make quality`
   and `make smoke`/`make dogfood` only against disposable resources.
4. **Changed flows and upgrades.** Exercise the changed user flow and its failure
   path. For model/auth/routing changes, obtain a real model response through the
   actual product, using an authorized provider. For startup/config/persistence
   changes, verify fresh startup and same-volume restart/upgrade, preserving saved
   engagement/conversation data. Blue/MCP/plugin changes need their affected real
   boundary covered; do not represent an unconfigured component as verified.
5. **Candidate distribution.** Download the candidate launcher from the draft,
   verify its checksum/version, and repeat the product smoke test with the
   versioned images and digests in that candidate. Record actual service health,
   CLI connection and changed behavior. Source builds and mocks do not replace
   this check. Keep evidence free of credentials, tokens and private target data.
6. **Publication readiness.** Verify the candidate's three wheels and sdists,
   launcher assets, config and skill checksums. For each distinct image in the
   [release build matrices](.github/workflows/release.yml), verify the version,
   supported platforms, manifest digest, signature and SBOM results. Compare
   image names against `image-digests.txt` and `release-candidate.txt`. Count
   each image once even when the workflow builds its platforms separately.
   The candidate job verifies the
   downloaded Linux launcher digest and reported version, checks config against
   the manifest, compares rendered default-service image tags to
   the candidate inventory, and checks one response from the pinned LiteLLM
   image with an isolated fixture. The same fixture in
   [Release proxy qualification](.github/workflows/release-proxy-qualification.yml)
   can run before tagging with a locally built image. Neither is a launcher
   install, a live provider response, or a substitute for the downloaded-product
   smoke test.
   Review attestation warnings explicitly.
   Record the successful candidate run ID and the SHA-256 of the downloaded
   `release-candidate.txt` with the qualification evidence. Drafts/tags alone
   are not a release.

## 4. Publication and change history

1. Generate additions to [CHANGELOG.md](CHANGELOG.md) mechanically from PR
   metadata with `scripts/changelog/sync.py`. People and agents must not
   hand-write Proposed entries. Link the canonical changelog from each PR
   description. The generator adds a concise status-neutral review record for
   each dedicated `docs(changelog): sync` PR; the linked PR is the source of
   its current merge state. This avoids an endless protected-PR chain of
   self-corrections while keeping the maintenance work recorded. The generator
   fills missing sync review records from PR #2092 onward; older omitted sync
   PRs remain omitted to avoid rewriting earlier release history. Review the
   [daily batch](https://github.com/BitterSecurity/Decepticon/actions/workflows/changelog-append.yml).
   When no sync PR is open it generates a review patch for missing merged entries
   and merged-status corrections without repository write access. Use one
   dedicated `docs(changelog): sync` PR against `main`, updating that PR
   rather than opening another. Regenerate
   with `python3 scripts/changelog/sync.py` from latest `main` in the sync
   worktree; keep ordinary review and required checks. Before qualification,
   run `python3 scripts/changelog/sync.py --require-current` at the proposed
   SHA. A nonzero exit blocks qualification. Unlike `--check`, this fails on
   pending entries and merged-status corrections, including older Proposed
   sync records. Neither check writes files.
2. Record the selected SHA and version rationale. Tag only after the source gates
   pass and a maintainer authorizes building a candidate:
   ```bash
   git tag -a vX.Y.Z <verified-main-sha> -F <reviewed-release-notes-file>
   git push origin refs/tags/vX.Y.Z
   ```
   The tag starts the candidate build in [release.yml](.github/workflows/release.yml).
   It builds the launcher, version-tagged images and a `python-dist` Actions
   artifact. It leaves a draft with `image-digests.txt` and `release-candidate.txt`;
   it does not publish to PyPI, move channels or undraft.
3. Once the downloaded artifacts pass qualification, authorize publication by
   dispatching that same workflow **on the immutable tag**, not `main`:
   ```bash
   gh workflow run release.yml --ref "v$VERSION" \
     -f "candidate_run=$CANDIDATE_RUN" -f "candidate_sha256=$CANDIDATE_SHA256"
   ```
   Use the successful build run ID and the approved manifest SHA-256 from step 6
   of the gates above. The dispatch verifies the tag/commit and artifact bytes,
   checks any existing PyPI files against the candidate before uploading, and
   verifies the full published file set before promoting final images and
   undrafting. Final promotion is serialized across versions and rejects a
   candidate older than a published final. Do not dispatch from an older tag
   that lacks the candidate workflow. Publication across PyPI, GHCR and GitHub
   is not atomic.
4. Publish reviewed release notes: highlights, fixes, breaking/upgrade notes,
   known limitations, PR links and measured verification. Confirm actual public
   release metadata and downloadable assets. Never announce success from a tag
   push or from a single green build job.
5. **After actual publication**, move only included merged entries to
   `[X.Y.Z] — YYYY-MM-DD`, using the real `published_at` date (UTC), and update
   compare links in CHANGELOG.md. Do not invent a release date or
   mark a failed draft released. A small post-publication docs PR can record the
   real date; keep that post-tag documentation change under Unreleased and do not
   move the immutable tag to include it. No runtime version bump is needed.
6. Confirm the public version/assets, full workflow result, update command and
   final issue/PR dispositions. After a landing installer deployment, run
   [Public installer integrity](.github/workflows/installer-integrity.yml) with
   the two SHA-256 values from the reviewed, pinned installer source and the
   expected latest final tag. Cross-repository callers must pin both the
   reusable workflow and its `source_sha` input to the reviewed source commit.
   Set the matching `REVIEWED_INSTALL_SHA256`,
   `REVIEWED_INSTALL_PS1_SHA256` and `REVIEWED_RELEASE_TAG` repository variables
   for scheduled checks. Do not trust a hash computed from the live response
   as its own reference. This is a byte and release metadata check; it never
   executes either public installer. Clean only owned test resources and
   private auth copies; preserve evidence. Report any remaining limitation
   accurately.

## 5. Channels and upgrade compatibility

See [update-channels.md](docs/update-channels.md) for implemented behavior:

- **latest** is the default and selects the newest published final. It does not
  track `main`. The final release moves `:latest` for each image in the
  approved digest manifest.
- **stable** is opt-in and normally waits at least **seven days** after publication.
  The scheduled promotion workflow enforces a seven-day minimum. Client-side
  resolution has documented first-release/fallback exceptions; a channel is not
  proof of successful tests or zero defects.
- Pre-releases are explicitly installed and advance neither final channel.
- Update checks offer **Update now / Skip**, with Skip selected. Non-interactive
  startup does not install automatically. Users can explicitly run
  `decepticon update --channel latest`. Switching channels does not downgrade.
- Install matching launcher, images and configuration. Document migrations,
  backup/rollback compatibility and supported prior versions when applicable;
  ordinary compatible updates must not require deleting credentials or volumes.

**GHCR stable approval.** Age alone never authorizes a `:stable` retag.
The release owner submits a reviewed change to
[stable-approval.json](.github/stable-approval.json) on protected `main`.
Set `status` to `approved`, `version` to the exact final version without `v`,
and `evidence` to the full URL of this repository's qualification issue, PR or
Actions run. Reviewers check the evidence and absence of blocking incidents.
A newer eligible final does not inherit an older approval. Seven days is the floor.

For an incident, stop any in-flight promotion, then set `status` to `hold`
and both other fields to `null` by PR. The job reads current `main` before
registry login, including on reruns. A hold does not undo earlier tag writes.
Verify existing channel tags and warn users separately: installed launchers
and installers can select GitHub releases directly, independently of GHCR.

## 6. Failure, recovery and hotfixes

- Failed pre-publication builds remain incomplete, not released. Investigate the
  failing job. Retry transient failures at the same tag/SHA; source changes go
  through a corrected PR and a new version, never a moved tag.
- For a failed manual publication, rerun its failed jobs with the same inputs,
  either from the original run or via
  [release-recover.yml](.github/workflows/release-recover.yml). Recovery accepts
  that failed publication run ID, not an arbitrary version, and cannot
  independently move channel tags. If artifacts change, stop and qualify the
  exact candidate again. Never overwrite a published distribution.
- Moving multiple registry channel tags is sequential, not transactional. If
  promotion fails partway, retain the draft, verify every image and recover the
  intended channel set. A retry must not obscure an artifact mismatch.
- For a published regression, disclose the affected version and workaround, stop
  inappropriate stable promotion, and ship a verified new Patch/Minor/Major as
  classified above. Mark an affected PyPI version yanked when appropriate; never
  replace its files. Do not silently relabel an older version as a newer release.
- Automatic updates are forward-only. Restoring an earlier image tag does not
  downgrade installed launchers or reverse a database migration. Any rollback
  needs explicit version/config pins and proven data compatibility or a backup;
  deleting a user's database is not a recovery procedure.

## Workflow outputs

| Job | Output |
| --- | --- |
| `build-python` | Three versioned candidate wheels and sdists in the `python-dist` artifact. |
| `launcher` | Six platform binaries, draft release, binary/config/agent-skill checksums. |
| `docker` | Multi-arch LiteLLM, Quantum Agent, CLI and Skillogy. |
| `docker-heavy` / `docker-heavy-merge` | Native amd64/arm64 builds for sandbox, c2-sliver and OpenShell gateway. REA supports amd64 only. |
| `stage-candidate` | Attach the image-digest manifest and candidate record to the draft. |
| `publish-pypi` | Verify the approved candidate and upload its prebuilt distributions through Trusted Publishing. |
| `publish-release` | Match published PyPI digests and image manifests, promote final `:latest`, undraft. |
| `promote-stable.yml` | Promote the newest age-eligible final to `:stable`, separately. |

Images are signed with Cosign and have CycloneDX SBOM jobs. Consult workflow
results for attestation warnings; the SBOM policy includes bounded retries and a
warning fallback. `image-digests.txt` records manifest digests for immutable image
pins, covering the published platforms:

```yaml
image: ghcr.io/bittersecurity/decepticon-litellm@sha256:<digest>
```

## Submodules

`benchmark/xbow-validation-benchmarks` is a submodule. Use
`git submodule update --init --recursive` to obtain its pinned code for benchmark
runs. `benchmark/MHBench` is optional and needed only for that provider.
