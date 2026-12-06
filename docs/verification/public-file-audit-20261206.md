# Public repository file audit — 2026-12-06

PR: [#1255](https://github.com/BitterSecurity/Decepticon/pull/1255).

## Scope and decision

The current tracked tree contained six legacy media files with no filename
references in its code or documentation. The English and Korean READMEs use
other tracked assets and a GitHub-hosted demo attachment. Repository issue
searches also found no references to the six filenames. This change removes
only those files:

| File | Bytes |
| --- | ---: |
| `assets/cli.png` | 68,564 |
| `assets/demo.gif` | 7,488,771 |
| `assets/demo.mp4` | 6,550,970 |
| `assets/issue1.png` | 1,310,976 |
| `assets/issue2.png` | 2,439,566 |
| `assets/issue3.png` | 2,682,382 |
| **Total** | **20,541,229** |

At the time of PR #1255, the tracked `.entire` directory contained three project
configuration and guidance files totaling 6,475 bytes. `AGENTS.md` and
`CLAUDE.md` referred to its agent guide, and project Codex hooks used Entire.
Its settings disabled session uploads. Local settings, temporary files,
metadata, logs, and local redactors were ignored; no Entire session or
checkpoint refs were found on the public remote under `refs/entire/*`,
`refs/heads/entire*`, or `refs/notes/*` during that audit. A subsequent local
developer-tooling change removes `.entire/` and `.codex/` from the tracked tree
while preserving the 2026-12-06 observation as historical evidence.

The checked-in Skillogy graph is copied into its Docker image. The compressed
HTTP and agent-parity evidence is referenced by result documents. Those files
remain. Some historical verification records contain local machine paths;
this change does not quote, alter, or remove those records.

## Verification and limits

- Before deletion, each of the six files was tracked and a literal filename
  search across tracked code and documentation returned zero matches.
- After deletion, `git diff --check` passed and README asset references still
  resolve to retained files. No runtime or image build is needed for removal
  of unreferenced media; `.dockerignore` already excludes `assets` from image
  build contexts.
- External links outside this repository may not be indexed by the searches.
  Removing files from the current tree does not erase their existing Git
  history or by itself reduce the size of a full historical clone.
