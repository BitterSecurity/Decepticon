# Local storage cleanup, 2026-12-17

This record covers disposable files removed while preparing local Decepticon Rust and desktop verification. Source branches, current build caches, top-level executables, and Entire session records were retained.

## Measured result

The same storage sampler reported these values in Korea Standard Time. The Ubuntu figure is filesystem usage inside the WSL image. It is not the Windows space occupied by that image.

| Sample | C: available | Ubuntu used | Ubuntu VHDX length |
| --- | ---: | ---: | ---: |
| 20:20, before cleanup | 2.06 GiB | 205.02 GiB | 256.44 GiB |
| 20:33, after cleanup | 2.06 GiB | 197.72 GiB | 256.44 GiB |

Ubuntu usage fell by 7.30 GiB. C: available space did not measurably increase because the VHDX file stayed the same size. `with-build-slot` still returned exit 75 at the 5 GiB C: admission gate. These samples include concurrent filesystem activity, so the 7.30 GiB difference is a net measurement, not a sum of file lengths.

## Files removed

| Item | Removed file length | Verification |
| --- | ---: | --- |
| Relocated, inactive private desktop Windows debug cache DLL, PDB, and EXP files | 518,912,227 B | No open files or symlinks; six EXE files retained. |
| Closed desktop prototype's `clients/desktop/src-tauri/target/debug/build` | 4,096,635,151 B | PR #1365 was closed as superseded; the directory contained compiler intermediates and no top-level executable. Its source branch and Entire files remain. |
| Inactive chat work Tauri host's `clients/desktop/src-tauri/target/debug/build` | 3,001,776,236 B | The source worktree and top-level artifacts remain. |

Each Rust target was checked for symlinks and active Cargo or Rust processes. Removal held the shared heavy build lock and that target's Cargo build, artifact, and cache locks. Git status remained clean in the two source worktrees.

## Worktrees retired

Three inactive worktrees were removed through `git worktree remove` after checking their HEAD, Git status, open file handles, and the current remote `main`. The local branch references remain. Their local hooks, Entire files, and audit notes were moved to the private storage maintenance archive and verified by SHA-256.

| Worktree | Reason |
| --- | --- |
| `decepticon-pin-base-images-20261217` | Verification checkout; HEAD is an ancestor of remote `main` and has no unique source changes. |
| `decepticon-checkpoint-session-1444-review` | Verification checkout; HEAD is an ancestor of remote `main` and has no unique source changes. |
| `decepticon-quantum-native-openshell-policy` | PR #1270 merged; local HEAD is an ancestor of that PR's merged head. Its untracked audit note was archived. |

The retirement audit found 195 linked Decepticon OSS worktrees before these removals. Other worktrees remain because they hold open PRs, unique commits, current task work, or unreviewed local files. A closed PR alone did not qualify a worktree for removal.

## Remaining storage gate

The routine cleanup dry run found 0 B of eligible aged files. The previously authorized, age-filtered Docker BuildKit prune also reclaimed 0 B. The Ubuntu VHDX is not sparse. Recovering C: space from the freed Ubuntu blocks requires the separate offline WSL compaction procedure, which interrupts Ubuntu and was not run in this cleanup. C: must be sampled again after that procedure before retrying native builds.

The measurements came from `scripts/status.py` in the local disk maintenance skill, `df -B1`, `du -sb`, Git worktree and PR checks, and the shared build-slot admission result. This documentation change does not change product behavior.

## Follow-up worktree retirement at 20:54 KST

Two more inactive checkouts were removed after fetching `origin/main`, checking that each HEAD was its ancestor, and confirming no unique commits. Before removal, their files used 40,403,130 B and 40,947,280 B respectively. Their local Entire and Codex files, plus any `.audit` records, were copied to `~/.local/state/storage-maintenance/retired-worktrees-20261217/` with SHA-256 manifests.

| Worktree | Local state preserved | Result |
| --- | --- | --- |
| `decepticon-entire-native-20261216` | Six Entire and Codex files | Removed; branch had no PR or unique commits. |
| `decepticon-desktop-work-shell-20261217` | Nine Entire, Codex, and `.audit` files | Removed; only two untracked audit records remained. |

At 20:54 KST, `df -B1` reported 212,263,919,616 B used on Ubuntu and 2,216,538,112 B available on C:. These are point-in-time filesystem values, not a sum of removed file lengths. C: remains below the 5 GiB shared build admission threshold. Including this record's new worktree, the OSS main Git common directory has 193 linked worktrees; 191 point to commits not yet on `origin/main`, including open draft PRs and branches with no PR. They need source and PR review before retirement. The separate `decepticon_new` Git common directory has an open PR #1580 review worktree with seven staged source files; it was retained. The clean `decepticon-oss-main` checkout is the Git common directory and was retained.

## Closed Blue observer review checkout

The `decepticon-blue-observer-1459-review` worktree was retired after a content check, not because PR #1459 closed. Its local HEAD `000e4a9803` changed five paths under `blue_observer/` and `tests/ci/verify_rust_observation.py` from its merge base. Each path has the same content at current `origin/main`. Replacement PRs [#1469](https://github.com/BitterSecurity/Decepticon/pull/1469) and [#1474](https://github.com/BitterSecurity/Decepticon/pull/1474) actually merged. The checkout had clean Git status and no active file handles when removed. Its 40,691,452 B of files included two local Entire files, preserved with a SHA-256 manifest in the private retirement archive. The original HEAD remains reachable at `refs/storage-maintenance/verification/blue-observer-1459-review`, and the local branch was kept.

After removal and creation of this record's worktree, the OSS Git common directory has 193 linked worktrees, with 191 HEADs outside current `origin/main` ancestry. The `df -B1` sample reported 212,278,616,064 B used on Ubuntu and 2,204,639,232 B available on C:. Concurrent work and the new checkout affect these totals; the removed file length is not a measured volume recovery. The C: build gate remains below 5 GiB.
