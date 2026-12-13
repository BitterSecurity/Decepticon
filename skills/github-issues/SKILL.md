---
name: github-issues
description: Create, triage, and close GitHub issues through the gh CLI. Use when the user asks to file a new issue, turn a finding, bug, or task into an issue, list or search open issues, label, assign, comment on, edit, or close them, or batch-issue work across the user's repositories.
---

# GitHub Issues

File and manage issues with `gh`. Check auth and resolve the target repository
before writing anything; never guess an owner/repo when the git remote or the
user names one.

```bash
gh auth status                      # must show a logged-in account
gh repo view --json nameWithOwner   # resolves owner/repo from the git remote
```

If `gh` is missing or auth fails, fix that first — every command below needs
both. For a repo the user does not name, default to the one the current
directory's git remote points at (`origin`).

## Create an issue

Write the body to a file (or heredoc) so quoting survives, then pass it with
`--body-file`. Title: short and imperative. Body: what and why, then concrete
acceptance criteria the closer can check.

```bash
gh issue create \
  --repo thegram-one/i7m-gitops \
  --title "Rotate the registry TLS certificate" \
  --body-file - <<'EOF'
The registry certificate expires 2027-01-15.

- [ ] Issue a new certificate via cert-manager
- [ ] Roll the registry deployment
- [ ] Verify pushes and pulls from a node
EOF
```

Useful flags: `--label`, `--assignee @me`, `--milestone`, `--project`,
`--body` for one-liners. `gh issue create` prints the issue URL — report it.

Batch work: one `gh issue create` per item in a loop; keep titles unique so
duplicates are visible. Confirm before creating more than a handful of issues.

## Read and triage

```bash
gh issue list --repo O/R --state open --limit 30
gh issue list --search "assignee:@me state:open" --json number,title,labels
gh issue view 42 --repo O/R --comments
gh issue status            # branch/PR context when inside a repo clone
```

`--json number,title,labels,url` for machine-readable output; `--web` to open
in the browser. Search syntax: `gh search issues --help`-style qualifiers
(`is:open`, `label:bug`, `author:@me`, `repo:O/R`).

## Update and close

```bash
gh issue comment 42 --repo O/R --body "Reproduced on main."
gh issue edit 42 --add-label bug --add-assignee @me
gh issue edit 42 --title "New title" --body-file new-body.md
gh issue close 42 --reason completed   # or "not planned", "duplicate"
gh issue reopen 42
```

Close with a comment when the reason is not obvious from the diff or PR that
superseded it. Link the closing PR (`gh pr view` URL) in the issue, not the
other way around, unless the user wants both.

## Labels and projects

Labels must exist before use; create them when missing:

```bash
gh label list --repo O/R --limit 100
gh label create "needs-triage" --repo O/R --description "Untagged new issues"
```

Projects (v2): `gh project list --owner O`, add with
`gh project item-add <number> --owner O --url <issue-url>`.

## Error cases

- `HTTP 401` / auth errors: `gh auth login` (or refresh the token); the skill
  cannot work without a logged-in account.
- `Could not resolve to a repository`: wrong owner/repo or no access — run
  `gh repo view` to confirm, ask the user which repo.
- `could not add label`: the label does not exist yet — create it first.
- Rate limits: `gh api rate_limit -q .rate.remaining`; batch creates with
  short pauses rather than failing the whole loop.