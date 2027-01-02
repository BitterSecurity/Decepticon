# Versioned change tracking

For PR and issue work, inspect the full diff, discussion, review comments, and
verification evidence. Trace the root cause before declaring a fix complete.

The user reported GitHub Actions account billing/spending limits and requires
local verification. Run applicable checks locally and record actual results and
limitations. Inspect exact-head hosted checks when available; claim CI success
only when it actually ran. Open qualified PRs ready for review and preserve
repository protections.

Use the single root `CHANGELOG.md` for production/SaaS and OSS history.
Generate additions mechanically from PR metadata through the deterministic
changelog generator and protected review-PR publisher. People and agents must
not hand-write Proposed entries. When Actions cannot run, use the same
authenticated local generator/publisher without bypassing review or branch
protections. Do not claim automation is active until its workflow and required
repository permissions are enabled.

Group pending changes under Unreleased and preserve existing history and
references. Record releases using their real dates and product versions or
immutable release identifiers. Do not invent dates, bump unrelated versions,
create a second changelog, or edit another dirty worktree. SaaS releases and OSS
package versions remain independent. Link `CHANGELOG.md` from PR descriptions.

For each task, fetch and confirm the latest remote main, then create a separate
task branch/worktree from it. Preserve other dirty worktrees. After confirming
the task PR merged, remove its worktree only after checking for uncommitted,
unpushed or active/shared work.

For local Rust runtime compilation, use `scripts/dev-rust.sh` from the task
worktree. It shares one Cargo target under the Git common directory across
worktrees, defaults to incremental compilation off and two jobs, and uses the
local build-slot coordinator when installed. Keep full release verification;
the shared target is a development cache, not a release artifact. See
[Rust development builds](docs/development/rust-builds.md). Do not delete
existing Cargo caches or another task's artifacts to free space.

# Extension architecture

Before extending agents, skills, workflows or client adapters, read
[the extension contract](docs/design/extension-contract.md). Keep stable capability
cores, reusable SKILL.md knowledge, per-process WORKFLOW.md contracts and trusted
client launch/authorization adapters separate. Preserve immutable workflow pins,
OPPLAN ownership and optional explicit Plan mode.

# OSS release policy

Before selecting a version, tagging, publishing or recovering an OSS release,
follow [RELEASE.md](RELEASE.md): classify by compatibility/user impact, verify
actual WSL product and candidate artifacts, preserve immutable versions and user
data, and record the actual publication date. A merged PR does not authorize a
release or require a version bump. SaaS identifiers remain independent.

# Rust HTTP servers

Use Axum when adding or porting Rust HTTP server code.

# Required CI results

| Rule | Enforcement |
|---|---|
| CI aggregation accepts only success or intentional skipped results; incomplete, unknown and missing results fail. | Actual workflow Bash exercised by tests/ci/test_ci_aggregate.py, including the historical abandoned-run reproduction. |

# Entire development and privacy

Use the official Entire skills when Entire is enabled locally. See
[setup and qualification](docs/operations/entire-native-development-20261115.md).
If using Entire, preserve its configured mirror and Trail review gate; do not
detach or bypass them. Every PR still follows the repository's GitHub review
protections. Keep Brain local-only with `ENTIRE_BRAIN_NO_EGRESS=1` in the
operator's environment. Keep checkpoint uploads
disabled for public source; do not attach sessions containing private work.

# Model credential binding

| Invariant | Enforcement |
| --- | --- |
| Binding a per-run proxy key retains the selected model's transport/protocol configuration and never silently dispatches with an environment key on binding failure. | `tests/ci/verify_proxy_key_transport.py`, real loopback HTTP/SSE and sync/async rejection cases; immutable historical middleware must fail all six regression assertions. |
