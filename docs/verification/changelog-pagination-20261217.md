# Changelog pagination verification

Issue #1497. Base: remote `main` at `1de0738a200c84faedb4b9333147bcadd0d837a1`.

The existing `gh pr list --limit 1000` call reached its cap and `sync.py --check` stopped with `ValueError` before changing `CHAGELOG.md`. The replacement reads the REST pull request pages with `state=all`, sorted by creation time ascending. This keeps existing PRs in place when their state changes and appends new PRs at the end. It filters merged rows after fetching each complete page, rejects malformed pages and duplicate PR numbers, and stops only after a page shorter than 100 rows.

| Check, 2026-12-17 | Result |
| --- | --- |
| New three-page metadata test before the fix | Failed because the existing method had no page size or page calls. |
| `python3 -m pytest -q scripts/changelog/test_sync.py` | 10 passed; includes multi-page, malformed-page, and duplicate-number cases. |
| `python3 scripts/changelog/sync.py --check`, run twice against live GitHub | Both runs exited 0 and reported `pending changelog entries: [1496]`, `pending merged-status corrections: []`. |
| `git diff --check` | Exit 0. |

This PR changes the metadata fetcher and its tests only. It does not write `CHAGELOG.md`. A separate sync PR will add #1496 after this fix merges. The local pytest configuration emitted one existing warning about `asyncio_mode`.
