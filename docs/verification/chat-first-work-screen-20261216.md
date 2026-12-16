# Chat-first Work screen verification

Source stage on 2026-12-16. The work screen uses typed Tauri commands whose
host process is under separate implementation. This record does not claim a
native installed-app flow, model answer, RoE approval or agent execution.

## Frontend checks

- `npm ci --prefer-offline --no-audit --no-fund` at the repository root
  installed the locked npm workspace dependencies.
- `npm run typecheck -w clients/desktop` passed for the final TypeScript
  source.
- `bash /home/catow/.local/bin/with-build-slot npm run build -w
  clients/desktop` passed on the final source after `tsc --noEmit`: Vite
  transformed 72 modules and built in 462ms. Final assets included
  `index-BVpj58ud.css` (22.35 kB) and `index-fSvvwkho.js` (354.63 kB).
- `git diff --check` passed after the UI changes.

## Desktop browser flow

Ego Lite opened the Vite app at `http://127.0.0.1:1422/` in one TaskSpace.
The browser preview visibly identified its session-only demo state. At a
1280×800 desktop viewport, entering “Review the authorized staging API at
staging.example.test. Confirm the scope and exclusions before testing” created
one work. Its saved first message appeared in chat, the work appeared in the
rail, and the state advanced to “Ready for scope intake” after preview path
preparation. Switching to New work and back retained an unsent draft for the
selected work while the window stayed open. Reload recovered the demo work
and first message from tab session storage. The separate session preview opened
and returned to Works. The resulting image is
`C:\Users\catow\Pictures\Screenshots\decepticon-chat-work-ui-desktop-20261216.png`.
The Ego TaskSpace and Vite server were closed after verification.

The browser adapter does not exercise the native Tauri host or protected
WorkStore. Native first-message commit, restart, sidecar package and process
exit gates remain for the combined desktop integration.
