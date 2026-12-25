# Desktop shell verification, 2026-12-25

Branch: `cursor/desktop-shell-80b1`, from OSS `main` `ed87c9761d35570c778dc811514688144c397741`.
Host: Ubuntu cloud VM. Windows Tauri packaging was not run.

## Scope

The renderer shell now follows the desktop visual baseline at `5cc6b036`: detached toolbar, compact 64 px rail that expands to 218 px, one glass workspace, centered identity, 750 px chat column, floating composer, and a 248–292 px details panel. Chat and work state still go through `clients/desktop/src/work-api.ts`. SaaS is not the base UI. No private reference name, brand asset, companion art, or private path is included.

## Commands and results

```text
npm run typecheck -w clients/desktop
# tsc --noEmit
# exit 0

npm run build -w clients/desktop
# tsc --noEmit && vite build
vite v8.4.4 building client environment for production...
✓ 84 modules transformed.
dist/index.html                            0.36 kB │ gzip:   0.26 kB
dist/assets/midnight-lake-C1dIblDv.webp  447.66 kB
dist/assets/daybreak-lake-CHSxgyHZ.webp  632.28 kB
dist/assets/index-BMigGiS0.css            17.54 kB │ gzip:   4.42 kB
dist/assets/index-CJ8MZGR8.js            367.36 kB │ gzip: 126.60 kB
✓ built in 164ms
# exit 0
```

`npm run dev -w clients/desktop` served `http://127.0.0.1:1422/`. Headless Chrome at 1120 × 780 measured:

| Surface | Result |
| --- | --- |
| Compact rail | 64 px |
| Expanded rail | 218 px |
| Chat column and composer | 750 px |
| Details panel | 248 px |
| First message | created one preview engagement and cleared the composer |
| Two works | switching restored each transcript; an unsent draft returned with its work |
| Details | opened, moved focus to Close, Escape closed it and restored focus to Show engagement details |
| Night atmosphere | `data-atmosphere=night` |
| Settings | opened the local settings page |

Browser preview uses tab-local data. These checks do not exercise the native Tauri host, `work_server`, or a Windows WebView2 window.

## Limitations

- Native Windows/macOS packaging and reopen were not run on this VM.
- AI intake replies, RoE approval, sandbox admission, and instruments remain unavailable in this shell.
- Hosted CI was not claimed. GitHub Actions billing limits still apply.
- Pixel comparison against a packaged reference window was not run; geometry was measured in the browser preview.

## Intake renderer regression

Head `2300e93f` failed CI job Tool-free Intake renderer regression with `FAIL: Cannot read properties of null (reading 'click')`. The fixture clicks `nav[aria-label="Engagements"] button[title=...]` and waits for `h1` to show the selected work title. The shell kept the compact rail, but the engagement list was a `div` and the chat pane had no `h1`.

After restoring that nav and a screen-reader `h1`, local Chrome against the Vite desktop server reported:

```text
PASS: late readiness, observation retry preserving chat, and stale work replies
```

`npm run typecheck -w clients/desktop` and `npm run build -w clients/desktop` still exited 0. Headless `--dump-dom` hung on this VM after writing GPU logs, so the fixture was driven through Chrome DevTools instead of dump-dom. Windows Tauri packaging was not claimed.
