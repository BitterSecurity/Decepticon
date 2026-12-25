# Open pull request disposition queue

Snapshot: 2026-12-17, `origin/main` at `8cfacc9f`. GitHub reported 63 open pull requests. This page records the next review or verification step for each PR. It does not approve a diff or treat a draft as mergeable. Refresh the GitHub state before acting on any row.

The target architecture is recorded in [desktop stack integration](../design/desktop-stack-integration-20261217.md) and [work-owned OpenShell sandbox admission](../design/work-owned-openshell-sandbox.md). The proposed desktop train uses one Rust `WorkStore` and one owned local service. RoE approval is a separate operator action. A later execution intent can admit one verified OpenShell sandbox for an approved work. The legacy desktop and artifact branches need a behavior-by-behavior comparison against this contract before closure.

## Current work and desktop train

| PR | Current role | Next gate |
| --- | --- | --- |
| [#1593](https://github.com/BitterSecurity/Decepticon/pull/1593) | Pin the authenticated LiteLLM model inventory request to its configured endpoint, stacked on #1532 | Run focused Rust tests at `ceb944ea` and a real local LiteLLM inventory request. The shared build slot stopped before compilation because C: had 2.6 GiB free, below its 5 GiB floor. |
| [#1592](https://github.com/BitterSecurity/Decepticon/pull/1592) | Share the trusted model route between Quantum API startup and Work Intake, stacked on #1526, #1532 and #1523 | Run focused Rust tests at `40112261`, a real Work Intake response and native model-setting flow after prerequisites land. The shared build slot stopped before compilation at the same C: floor. |
| [#1591](https://github.com/BitterSecurity/Decepticon/pull/1591) | Attach Tauri to an existing protected Work owner, stacked on #1576 and #1525 | Run focused Rust tests at `a1ba7075`, then measure native Windows same-home attach, service restart and owned-child exit after prerequisites land. The shared build slot stopped before compilation at the same C: floor. |
| [#1580](https://github.com/BitterSecurity/Decepticon/pull/1580) | Save a separate unsent composer draft for each Work | The revision transaction and real-service stale-write checks passed source review. Repeat the focused local Rust test at `e981cd43` after C: reaches the shared build threshold; update the PR's verification record before merge. |
| [#1576](https://github.com/BitterSecurity/Decepticon/pull/1576) | Protected local attach transport for one Work owner | Hosted Rust and image jobs passed. Verify local two-process attach, same-home launch race, stale endpoint replacement, and native Windows pipe ACL at `0c1a13ed`; then connect clients to the service. |
| [#1567](https://github.com/BitterSecurity/Decepticon/pull/1567) | Reference desktop native Work shell presentation, stacked on #1525 | Windows package and persisted Work reopen; browser preview and accessibility checks passed. |
| [#1540](https://github.com/BitterSecurity/Decepticon/pull/1540) | Durable, inert execution intent stacked on #1536 | Repeat focused Rust tests at the exact head; admission still needs a complete sandbox inventory and observed effective mount. |
| [#1537](https://github.com/BitterSecurity/Decepticon/pull/1537) | Local model settings, stacked on #1536 | Native Windows repeat save, key ACL, package, and real provider flow. |
| [#1536](https://github.com/BitterSecurity/Decepticon/pull/1536) | Desktop RoE context compare-and-swap, stacked on #1529 | Native approval flow with #1535 and a real saved timeline. |
| [#1535](https://github.com/BitterSecurity/Decepticon/pull/1535) | Service-side stale turn and candidate rejection, stacked on #1528 | Integrate the desktop request and verify the native conflict flow. |
| [#1532](https://github.com/BitterSecurity/Decepticon/pull/1532) | Current-main replacement for #1411 model route selection | Resolve the authenticated inventory transport in #1593, run a real LiteLLM startup and model route check, then use the same rule in Work Intake through #1592. |
| [#1531](https://github.com/BitterSecurity/Decepticon/pull/1531) | Desktop AI reply observation, stacked on #1529 | Integrate #1530 and #1526 with a real model and packaged app. |
| [#1530](https://github.com/BitterSecurity/Decepticon/pull/1530) | Authenticated intake readiness, stacked on #1526 | Local Rust service test and desktop integration. |
| [#1529](https://github.com/BitterSecurity/Decepticon/pull/1529) | Desktop RoE review card, stacked on #1525 | Integrate #1528 and #1535; verify native approval and digest pinning. |
| [#1528](https://github.com/BitterSecurity/Decepticon/pull/1528) | Authenticated RoE API, stacked on #1527 | Native Tauri request and approval flow. |
| [#1527](https://github.com/BitterSecurity/Decepticon/pull/1527) | Exact RoE bytes, approval receipt, and create-only publication, stacked on #1526 | Exact-head focused Rust checks and tests, then native Windows publication and Go/Rust RoE parity. |
| [#1526](https://github.com/BitterSecurity/Decepticon/pull/1526) | Tool-free Quantum intake from a saved work | Live configured model, restart recovery, and desktop service integration. |
| [#1525](https://github.com/BitterSecurity/Decepticon/pull/1525) | Tauri work shell and saved chat | Package and reopen the Windows app with the owned service; exact-head hosted Rust, image builds, and CI OK passed. |
| [#1523](https://github.com/BitterSecurity/Decepticon/pull/1523) | SQLite WAL initialization lock | Native Windows concurrent-open test; Linux focused tests passed. |

## Independent current-main repairs

| PR | Current role | Next gate |
| --- | --- | --- |
| [#1559](https://github.com/BitterSecurity/Decepticon/pull/1559) | Pin direct runtime packages and fail Blue startup on install error | Local Skillogy and LiteLLM image startup, Skillogy API, and real Blue installation; hosted image builds passed. |
| [#1558](https://github.com/BitterSecurity/Decepticon/pull/1558) | Pin Havoc to an immutable upstream commit | Local image build and benign startup; exact-head hosted source assertion and build passed. |
| [#1516](https://github.com/BitterSecurity/Decepticon/pull/1516) | Current-main replacement for #1377 step budget | Exact-head local all-target Rust verification; live model behavior remains unmeasured. |
| [#1503](https://github.com/BitterSecurity/Decepticon/pull/1503) | Current-main replacement for #1350 exposure hardening | Live OpenShell, BloodHound, and Podman exposure check. |
| [#1494](https://github.com/BitterSecurity/Decepticon/pull/1494) | Current-main replacement for #1413 placeholder provider handling | Focused local Rust test and actual provider startup; normal scan preflight remains separate. |
| [#1493](https://github.com/BitterSecurity/Decepticon/pull/1493) | Merged opt-in Rust workspace backup | [Exact-head Linux qualification](https://github.com/BitterSecurity/Decepticon/pull/1493#issuecomment-7834601606) passed on native scratch storage. This does not cover databases, checkpoints, or live Work. |
| [#1492](https://github.com/BitterSecurity/Decepticon/pull/1492) | Current-main replacement for #1417 graph factory | Focused local Rust test and graph construction check. |

## Legacy desktop execution and presentation train

These PRs form a stacked branch train. Their base branches are not current `main`, and the base of #1418 has no open root PR. Keep each open until its distinct behavior is present in a verified replacement, already on `main`, or explicitly retired with evidence. The new shell in #1525 does not by itself replace execution, findings, or instruments.

| PR | Distinct behavior to account for | Next gate |
| --- | --- | --- |
| [#1464](https://github.com/BitterSecurity/Decepticon/pull/1464) | Reference glass workspace on the old execution stack | Compare any remaining behavior with #1567; keep old run and instrument behavior mapped separately. |
| [#1454](https://github.com/BitterSecurity/Decepticon/pull/1454) | Saved browser frames | Port after work-scoped browser grants and run identity exist. |
| [#1452](https://github.com/BitterSecurity/Decepticon/pull/1452) | Repeat runs | Port after durable run intent and retained findings. |
| [#1449](https://github.com/BitterSecurity/Decepticon/pull/1449) | Browser selection at Start | Bind selection to one admitted work sandbox. |
| [#1443](https://github.com/BitterSecurity/Decepticon/pull/1443) | Pinned evidence capture | Check sandbox source and finding revision before porting. |
| [#1440](https://github.com/BitterSecurity/Decepticon/pull/1440) | Exact finding revision detail | Port after authoritative finding projection. |
| [#1439](https://github.com/BitterSecurity/Decepticon/pull/1439) | Finding projection into saved work | Validate committed artifact source and revision. |
| [#1438](https://github.com/BitterSecurity/Decepticon/pull/1438) | Work-bound artifact tools | Admit only through the verified work sandbox. |
| [#1437](https://github.com/BitterSecurity/Decepticon/pull/1437) | Pending artifact revisions | Compare with the artifact authority train below. |
| [#1435](https://github.com/BitterSecurity/Decepticon/pull/1435) | Specialist activity and avatars | Port saved event identity and distinct speaker display. |
| [#1434](https://github.com/BitterSecurity/Decepticon/pull/1434) | Findings and evidence view | Port after committed finding projection. |
| [#1433](https://github.com/BitterSecurity/Decepticon/pull/1433) | Model and sandbox connection settings | #1537 covers model setup only; map OpenShell settings to work admission. |
| [#1430](https://github.com/BitterSecurity/Decepticon/pull/1430) | Approved work Start | Require verified work sandbox and durable run claim. |
| [#1429](https://github.com/BitterSecurity/Decepticon/pull/1429) | Claimed execution owner | Reconcile one run and uncertain external effects after restart. |
| [#1428](https://github.com/BitterSecurity/Decepticon/pull/1428) | First Quantum run input | Pin chat and approved RoE revision to the run. |
| [#1427](https://github.com/BitterSecurity/Decepticon/pull/1427) | Coordinator and specialist graph assembly | Use the shared graph factory from #1492. |
| [#1426](https://github.com/BitterSecurity/Decepticon/pull/1426) | Work-bound graph tools | Prove one sandbox and effective policy at tool admission. |
| [#1425](https://github.com/BitterSecurity/Decepticon/pull/1425) | Graph observation policy | Port after the work-owned execution graph. |
| [#1424](https://github.com/BitterSecurity/Decepticon/pull/1424) | Atomic run terminal state | Verify completed, failed, and uncertain run recovery. |
| [#1423](https://github.com/BitterSecurity/Decepticon/pull/1423) | Reopened run observations | Render committed event pages after restart. |
| [#1422](https://github.com/BitterSecurity/Decepticon/pull/1422) | Saved Quantum run events | Bind checkpoint and event sequence to the work. |
| [#1421](https://github.com/BitterSecurity/Decepticon/pull/1421) | Protected Quantum saver | Keep saver outside the sandbox and pin its work identity. |
| [#1418](https://github.com/BitterSecurity/Decepticon/pull/1418) | Claimed run observations | Compare saved event schema with the new WorkStore. |

## Artifact authority train

| PR | Distinct behavior to account for | Next gate |
| --- | --- | --- |
| [#1453](https://github.com/BitterSecurity/Decepticon/pull/1453) | Workspace artifact cutover | Prove the candidate view before changing authority. |
| [#1448](https://github.com/BitterSecurity/Decepticon/pull/1448) | Immutable view readiness | Validate revision manifest and restart behavior. |
| [#1441](https://github.com/BitterSecurity/Decepticon/pull/1441) | Workspace artifact owner | Compare PostgreSQL owner with WorkId and Quantum saver. |
| [#1431](https://github.com/BitterSecurity/Decepticon/pull/1431) | Specialist document returns | Validate returned provenance before mutation. |
| [#1402](https://github.com/BitterSecurity/Decepticon/pull/1402) | Create-only artifact snapshot publication | Verify OpenShell and Quantum publication on a real filesystem. |
| [#1399](https://github.com/BitterSecurity/Decepticon/pull/1399) | Checkpoint-owned artifact mutations | Reconcile with #1402 and workspace artifact authority. |

## Other open PRs

| PR | Current role | Next gate |
| --- | --- | --- |
| [#1571](https://github.com/BitterSecurity/Decepticon/pull/1571) | Route an unscoped launcher selection to Plan | The existing Python Plan graph cannot take a first turn without a materialized RoE under OpenShell. Keep draft until the launcher and TUI use the shared Rust Work intake service and a real first-turn, approval, and Red transition are measured. |
| [#1444](https://github.com/BitterSecurity/Decepticon/pull/1444) | Saved-session audit CLI | Resolve requested review for pre-#1564 metadata-free sessions and test one real saved conversation across two servers. |
| [#1420](https://github.com/BitterSecurity/Decepticon/pull/1420) | v2.2.2 hotfix review branch | Review-only; do not merge into current `main`. Resolve its release disposition separately. |
| [#1414](https://github.com/BitterSecurity/Decepticon/pull/1414) | Optional vulnresearch graph startup | Rebase off old CI stack and test startup, registration, and absence behavior. |
| [#1412](https://github.com/BitterSecurity/Decepticon/pull/1412) | Stale OpenShell retirement | Rework around WorkId ownership and verified one-sandbox inventory. |
| [#1410](https://github.com/BitterSecurity/Decepticon/pull/1410) | Subscription credential refresh | Verify live atomic relogin with non-root LiteLLM from #1409. |
| [#1409](https://github.com/BitterSecurity/Decepticon/pull/1409) | Non-root LiteLLM image | Build current image and verify amd64, arm64, Prisma, and credential mounts. |
| [#1387](https://github.com/BitterSecurity/Decepticon/pull/1387) | ScopeBench Lite adapter | Run one real pinned raw/scoped pair and record the score. |

## Resolved since the previous snapshot

[#1581](https://github.com/BitterSecurity/Decepticon/pull/1581) merged after its revised bookmark privacy policy. Its author recorded affected Linux and Windows tests. It is no longer in the open queue. [#1590](https://github.com/BitterSecurity/Decepticon/pull/1590) synchronized the merged #1586–#1588 change history in the separate mechanical `CHAGELOG.md` flow.

[#1577](https://github.com/BitterSecurity/Decepticon/pull/1577), [#1578](https://github.com/BitterSecurity/Decepticon/pull/1578), and [#1579](https://github.com/BitterSecurity/Decepticon/pull/1579) merged. [#1582](https://github.com/BitterSecurity/Decepticon/pull/1582) generated their `CHAGELOG.md` entries together with the entry for merged #1573. These changes are on the current `main`; do not reopen their PRs as pending work.

[#1501](https://github.com/BitterSecurity/Decepticon/pull/1501) and [#1509](https://github.com/BitterSecurity/Decepticon/pull/1509) merged. The superseded drafts [#1350](https://github.com/BitterSecurity/Decepticon/pull/1350), [#1351](https://github.com/BitterSecurity/Decepticon/pull/1351), [#1377](https://github.com/BitterSecurity/Decepticon/pull/1377), [#1381](https://github.com/BitterSecurity/Decepticon/pull/1381), [#1413](https://github.com/BitterSecurity/Decepticon/pull/1413), [#1417](https://github.com/BitterSecurity/Decepticon/pull/1417), and [#1455](https://github.com/BitterSecurity/Decepticon/pull/1455) closed without merging. Their closure comments identify the retained work and replacements.

Since the prior snapshot, [#1365](https://github.com/BitterSecurity/Decepticon/pull/1365) and [#1368](https://github.com/BitterSecurity/Decepticon/pull/1368) closed as obsolete desktop boundaries. [#1411](https://github.com/BitterSecurity/Decepticon/pull/1411) closed after exact-head comparison with its current-main replacement #1532. All three replacement paths remain draft or incomplete. #1351's unsafe Havoc promotion and recovery behavior was not merged. Docker base digest maintenance remains tracked in [#1552](https://github.com/BitterSecurity/Decepticon/issues/1552).

## Current-main replacement review

This is a disposition check, not a merge or retirement decision for a stacked
branch. Compare the individual behavior at the actual head before closing a PR.

| Open work | What merged | What is not covered |
| --- | --- | --- |
| #1567 and #1464, desktop shell | #1629 provides native protected attach; #1635 adds the lake shell and #1637 its Windows caption. | Reopen the installed native app and compare retained Work and accessibility behavior. A shell merge is not a replacement for separately saved views. |
| #1530 and #1531, intake status and saved replies | #1641 adds durable tool-free intake through native attach. [#1656](https://github.com/BitterSecurity/Decepticon/pull/1656) carries the exact #1651 shadow head into normal draft review. | Packaged desktop readiness, delayed reply, and failed observation recovery are not established by the service merge. |
| #1537, local model settings | #1643 shares the trusted route resolver and #1641 calls it. | This is not the native settings form, credential persistence, or a verified provider flow from that form. |
| #1571, unscoped launcher entry | #1627 and #1641 provide local attach and tool-free intake. | The launcher-to-Work handoff is not implemented by those merges. Do not merge the old path into a graph that requires scope. |
| #1527–#1529, #1535, #1536 and #1540, approval boundary | #1641 explicitly does not approve or publish RoE. | Keep independent approval, revision conflict, and cross-user denial checks with their respective branches. |
| #1434, #1440 and the artifact storage train | #1579 is an explicitly reviewed offline pack; it is not an authoritative Work view. | Exact revision inspection, restart durability and the single-writer contract tracked by #1436 and #1396 are not replaced. |

## Refresh rule

For live membership, use the [readiness summary](https://github.com/BitterSecurity/Decepticon/actions/workflows/readiness.yml)
or `python3 scripts/maintenance/readiness.py`. Record owners with assignees and
explicit dependencies on a `Depends on #123` line in the PR body. A missing
open parent is a review signal, not permission to discard a branch. Record
the replacement, retained behavior or explicit retirement before closure.

Use `gh pr list --repo BitterSecurity/Decepticon --state open --limit 100` to refresh membership. Use `gh pr list --repo BitterSecurity/Decepticon --state open --limit 100 --json number --jq length` to check the count. For a decision, inspect the exact head, base, changed files, current `main`, review comments, and the required live or native gate. A closed PR needs a recorded replacement or explicit reason. A merged PR needs the applicable local verification record. `CHAGELOG.md` is generated in a separate post-merge synchronization PR.
