# Desktop model connection settings verification · 2026-12-17

This stack adds a local model profile to the Tauri desktop host. It is based on
desktop RoE CAS PR #1536, which itself is still draft. The worktree was created
from fetched `origin/main` at `42c34880`; the final stacked diff contains only
this task's commits. No OpenShell endpoint or sandbox image is required to
save a model connection or start a chat work.

## Observed

- At writer code head `d5509b5b`, `npm run typecheck --prefix clients/desktop`,
  `cargo fmt --all -- --check`, and `git diff --check` passed. The final owner
  cherry-pick has the same code tree.
- Ego Lite browser preview at `907 × 700` showed the model dialog, loopback
  model URL and model ID/key inputs, and disabled native-only Save. The preview
  explicitly says it saves nothing. A prefilled chat draft remained intact
  while opening and closing the dialog. Tab stayed inside the dialog; Escape
  closed it and restored focus to the Model settings button.
- The first screenshot revealed that the primary button was clipped below the
  dialog viewport. The first footer revision exposed the button but put
  save/error messages inside the scrollable fields, where they could be hidden.
  After moving notices to a fixed area, the same `907 × 700` Ego viewport
  measured the dialog at y=25–675, notices at y=219.4–255.4, fields at
  y=267.4–516.8, and the full button at y=557.6–603.2. The button remained
  disabled in browser preview; only the form fields scroll.
- Current screenshot:
  `C:\Users\catow\Pictures\Screenshots\decepticon-model-settings-fixed-status-footer-20261217.png`.
  Earlier superseded evidence:
  `C:\Users\catow\Pictures\Screenshots\decepticon-model-settings-preview-20261217.png`
  and `C:\Users\catow\Pictures\Screenshots\decepticon-model-settings-footer-visible-20261217.png`.
- Independent review of exact writer head `d5509b5b` found no remaining
  actionable code or browser UI defect. Earlier review found an incorrect
  pre-save status and missing modal focus containment; both were fixed before
  this re-review.
- A separate small Windows Rust/NTFS probe (outside the app) found that
  `std::fs::rename` replaced an existing destination successfully and the
  destination contained the second write. This checks a filesystem premise,
  not the packaged app's settings flow.

## Limits and follow-up

- Shared build slot exited 75 before Cargo compilation with C: at about
  4.7 GiB available, below its 5 GiB threshold. At the final measurement,
  C: had 4,960,886,784 bytes free and WSL had 805,684,043,776 bytes free.
  Native Windows app settings, repeated Save, key ACLs, packaging, and a real
  provider response remain unmeasured. The Rust URL validation test was added
  but not executed.
- The first work list read starts the local work server. A model profile saved
  after that read applies on the next app launch. The UI says so explicitly.
- Key rotation retains the old revision because the current child may still
  read its prior key path. A later lifecycle change should remove superseded
  revisions after the child has exited and the replacement profile is durable.
- `model_status` reports a saved profile or inherited environment settings,
  plus key presence. These checks do not verify that the model server accepts
  requests or that the selected route exists. The #1532 LiteLLM route
  validation and #1526 intake runtime are separate stack integrations.
