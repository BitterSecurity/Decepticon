# Chat-first Work screen verification

Source stage on 2026-12-16. The work screen uses typed Tauri commands whose
host process is under separate implementation. This record does not claim a
native installed-app flow, model answer, RoE approval or agent execution.

## Frontend checks

- `npm ci --prefer-offline --no-audit --no-fund` at the repository root
  installed the locked npm workspace dependencies.
- `npm run typecheck -w clients/desktop` passed again after the review fixes.
- `bash /home/catow/.local/bin/with-build-slot npm run build -w
  clients/desktop` passed on the final source after `tsc --noEmit`: Vite
  transformed 72 modules and built in 775ms. Final assets included
  `index-BVpj58ud.css` (22.35 kB) and `index-CG8_viGS.js` (356.26 kB).
- `git diff --check` passed after the UI changes.

## Desktop browser flow

Ego Lite opened the Vite app at `http://127.0.0.1:1422/` in one TaskSpace.
The browser preview visibly identified its session-only demo state. At a
1280×800 desktop viewport, entering “Review the authorized staging API at
staging.example.test. Confirm the scope and exclusions before testing” created
one work. Its saved first message appeared in chat, the work appeared in the
rail, and the state advanced to “Awaiting scope intake” after preview
preparation. The browser preview did not create local directories. Switching to New work and back retained an unsent draft for the
selected work while the window stayed open. Reload recovered the demo work
and first message from tab session storage. The separate session preview opened
and returned to Works. The initial image is
`C:\Users\catow\Pictures\Screenshots\decepticon-chat-work-ui-desktop-20261216.png`;
its earlier state copy is superseded by the copy check image below.
The Ego TaskSpace and Vite server were closed after verification.

The desktop browser review pass also checked a leading-blank-line first
message: its rail title normalized whitespace to `Review café staging API`,
while the saved message kept its original whitespace. Enter in a selected
work's draft inserted a newline without creating a work. The session preview
focused its Return button on entry; Escape returned focus to the rail button.
A pending `{requestId, SHA-256(content)}` marker survived reload without
storing the body; re-entering the exact message reused its ID and cleared the
marker after creation. Explicit New work cleared a pending marker. With 101
preview works, selecting the oldest visible work and refreshing kept the
selection and its first message. These browser checks used the explicit demo
adapter. The native path-conflict `needs_attention` reread is implemented in
the UI, but native host integration is required to exercise that failure.

The smallest secondary text is 10–11px and needs readability inspection in
the packaged Tauri window at the user's actual desktop scaling.

A final desktop browser copy check created a preview work and confirmed the
rail, conversation, and workbench all say “Awaiting scope intake”. The success
notice and workbench state explicitly say no local directories were created.
The current screenshot is
`C:\Users\catow\Pictures\Screenshots\decepticon-chat-work-ui-copy-20261216.png`.
The Ego TaskSpace and Vite server were closed after this check.

The browser adapter does not exercise the native Tauri host or protected
WorkStore. Native first-message commit, restart, sidecar package and process
exit gates remain for the combined desktop integration.
