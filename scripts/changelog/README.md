# Generated changelog reviews

Write PR titles and descriptions that explain the resulting behavior. Do not
hand-write entries in `CHANGELOG.md`. After merge, the generator adds the PR
link and title under Unreleased. Existing entries and dated history are kept.
This records merged source changes, not deployed or released behavior.

The daily or manually dispatched `Changelog review batch` workflow runs trusted
`main` code and updates one `automation/changelog` branch and ready review PR.
It has no pull-request trigger and never executes code from the review branch.
Only `CHANGELOG.md` is generated. Branch updates are fast-forward only; an
unrelated change on that branch or another open manual sync review stops the
publisher. Workflow concurrency serializes scheduled/manual runs. A concurrent
local run can fail its ref update and should be rerun; it cannot overwrite the
other writer. The dedicated publisher PR is omitted from new entries so its
merge does not create an endless chain of sync PRs. Historical sync records
are retained.

## When Actions cannot run

With an authenticated `gh` account that can write repository contents and open
PRs, run the same publisher from a trusted checkout containing this workflow:

```bash
python3 scripts/changelog/publish.py
```

The command uses GitHub's API and leaves the local checkout unchanged. It prints
the confirmed PR URL. A retry after branch creation but failed PR creation
reuses the branch. No-op runs do not create commits or PRs. It does not merge
reviews, force-update refs, change branch protections, or publish a release.

To inspect generated content locally in a dedicated sync worktree without
publishing, use `python3 scripts/changelog/sync.py`; `--check` reports pending
entries without writing. Before release qualification,
`python3 scripts/changelog/sync.py --require-current` fails if a sync is needed.

## GitHub permissions and verification

The workflow requests `contents: write` and `pull-requests: write`. Repository
or organization policy must [allow GitHub Actions to create pull requests](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/enabling-features-for-your-repository/managing-github-actions-settings-for-a-repository).
If that policy denies creation, the run fails and preserves the generated
branch; it does not report a PR as created. Use the authenticated local fallback
or enable the policy through the repository administrator.

PRs opened using `GITHUB_TOKEN` may require [approval before other Actions workflows run](https://docs.github.com/en/actions/concepts/security/github_token).
Complete required local verification and normal review; an unrun or missing
hosted check is not success. Do not bypass required checks or claim the
publisher has merged. Billing restrictions can also prevent the scheduled job
from starting. The local command remains the same generator and publisher.

Run the generator and publisher tests with:

```bash
python3 -m pytest scripts/changelog -q
```
