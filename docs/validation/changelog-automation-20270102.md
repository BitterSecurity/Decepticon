# Mechanical changelog publisher verification

Observed on 2027-01-02 UTC from main `9b6d89b016bedb27da4cb26cce869a1fb7df51e5`.

The previous daily workflow only uploaded a patch. Contributors and agents had
to author Proposed entries and open a sync PR manually. The replacement uses
the existing merged-PR generator and GitHub APIs to update one review branch.
The direct-main-write alternative was rejected because ordinary review and
branch protection must remain in force. No release or application runtime is
changed.

Local validation:

- `python3 -m pytest scripts/changelog -q`: 24 passed. This includes running the
  exact workflow Bash twice with a controlled `gh` executable and checking that
  it produces one generated commit and one ready PR without modifying the
  source checkout. Generator tests cover complete metadata pagination, title
  escaping, idempotence, preserving released content, old Proposed corrections,
  and excluding the automatic publisher's own merged PR.
- Publisher cases cover no pending work/no writes, retry after PR permission
  failure, a pre-existing manual sync review, unrelated branch files, and a
  concurrent ref update rejected with `force=false`.
- Four affected architecture test modules: 12 passed. Both pytest runs report
  the existing environment warning about the unknown `asyncio_mode` option.
- `uvx ruff check scripts/changelog` and `uvx ruff format --check scripts/changelog`:
  passed. Python compilation and `git diff --check` passed.
- Comparing the old and new file from `## [Unreleased]` onward verifies that all
  existing entries and dated history are byte-for-byte preserved. The header
  documents generation; the filename and live references become `CHANGELOG.md`.

The controlled API tests are not a live GitHub publication or a hosted Actions
run. No workflow, tag, release or repository setting was changed remotely during
verification. At inspection time, the repository workflow-permissions API
returned `default_workflow_permissions=read` and
`can_approve_pull_request_reviews=false`. An administrator must allow Actions
PR creation before the scheduled publisher can open a PR with `GITHUB_TOKEN`.
Billing limits can independently prevent the workflow from starting. The same
publisher can run locally with authenticated `gh`; required review and checks
still apply. Automation is not reported as active before merge and policy setup.
