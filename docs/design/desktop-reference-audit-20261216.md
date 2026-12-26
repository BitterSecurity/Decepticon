# Desktop reference audit: desktop visual baseline and Decepticon SaaS

Status: implementation reference, inspected on 2026-12-16 and rechecked from
remote `main` Git objects on 2026-12-17. The desktop visual baseline was
`5cc6b036`; Decepticon SaaS `main` was `36726ffc`. This records source behavior,
not a claim that the proposed desktop flow already works.

## Native boundary from the desktop visual baseline

The desktop visual baseline separates a Tauri 2 host (`src-tauri`), provider and
runtime adapters, an application core independent of Tauri, and a React renderer
(`src/desktop`). Its host owns the
app-local data directory, process lifetime, recovery, window events, theme
icons, menu, tray and typed IPC (`src-tauri/src/lib.rs`, `companion.rs`,
`chrome.rs`, `background.rs`). Its capability file lists commands available to
the main window, and its Tauri configuration restricts webview CSP and bundle
resources (`src-tauri/capabilities/main.json`, `src-tauri/tauri.conf.json`). The
React bridge parses responses and subscribes to host events
(`src/desktop/bridge.ts`). Windows packaging and a native verification harness
live under `scripts/desktop/`.

The reference `SecurityWorkspace` (`src/desktop/security-workspace.tsx`) is a fuller
screen with local status, Quantum API controls, activity scopes, records and
evidence. Its `SecurityChat` child uses header and side-panel portals. The
native `security_chat.rs` saves a turn under `SecurityChat` and `ReviewLease`,
calls the adapter, then records its reply. The Decepticon runtime adapter in the
reference adapters crate executes a bounded Python review bridge through an
installed runtime. This screen has no Decepticon work,
RoE approval, OpenShell binding, execution event stream or work-owned findings
service. Its React chat (`src/desktop/security-chat.tsx`) supplies useful draft
retry, focus and status behavior, but its Security thread cannot be treated as
an engagement.

## Desktop visual baseline screen and interaction audit

The visible desktop composition in `src/desktop/main.tsx` is a compact rail,
one mounted `WorkspaceSurface`, a central conversation, a Security workspace
and an optional detail panel. The native window starts at 1120 × 780 with a
760 × 560 minimum (`src-tauri/tauri.conf.json`). The rail expands to reveal
labels; the companion switcher sits above
the chat and pairs the current character with a short presence line. The reference
Security screen keeps the chat as the main surface and opens review details in
a side panel. `desktop.css` caps the general conversation width at 750 px,
while Security uses the available width and gives its detail panel a clamped
248–292 px. The composer docks over the transcript; `useChatDock` measures it
so the last message remains readable. This composition is more useful for the
desktop product than simply enlarging a web page.

`SecurityChat` keeps a draft per thread, sends with a stable UUID, shows the
optimistic turn, polls a running review and restores the draft after failure.
The header offers chat history, a new chat and a details toggle. The details
panel returns focus when closed and handles Escape; the transcript has a log
role and polite live updates. `main.tsx` also restores focus when leaving its
project panel and retains bounded back/forward navigation. These are concrete
desktop interaction patterns to carry over to a work switcher, event transcript
and findings/approval panel. The Decepticon composer must additionally show
the current work's RoE and run state; a disabled send needs a reason.

`WorkspaceSurface`, `ChatComposer` and `CompanionSelector` apply the glass
underlay to the shell, composer and small controls, while the text and review
content remain readable. `saas-glass/policy.tsx` switches to a solid surface for
reduced transparency, high contrast or forced colors, and motion is reduced
when requested. For Decepticon, use this material hierarchy and fallback, but
use the selected open-bot-avatar glass characters and agent roster rather than
the reference character art or companion carousel. The primary switcher identifies
**engagements**; specialist avatars identify the speaker and activity inside
that work. Avoid giving every tool event the same visual weight as a message.

The desktop acceptance flow is therefore: create a work by sending the first
message; return to any work from the rail without losing its draft; review and
approve the exact RoE in a side panel that can be dismissed and reopened; see
live progress beside the chat; open a finding and its evidence; draft a retest
back into the same work; close and reopen the window to observe the persisted
state. The same flow must show path provisioning and model failure as
recoverable work states, hold an explicit approval pending state, and show
sandbox provisioning failure as `NeedsAttention`. Stream loss must retain the
last committed events and display an uncertain run until the host reconciles
it. A denied or revoked tool grant must update the panel and explain why the
instrument is unavailable, without widening RoE. Check keyboard focus, Escape,
transcript scroll, reduced motion and solid-surface fallback on the packaged
Tauri app.

For Decepticon, put work identity, timeline, RoE receipts, grants, run state,
findings and sandbox binding in Rust core and the owned local service. Let the
Tauri Rust host supervise that service, own the operator action channel and
native lifecycle, and expose narrow typed commands/events to React. Use the
platform data directory for host preferences and credentials; resolve the
canonical Decepticon work root through the shared core. Keep authorization and
model/tool execution out of the renderer. Package and verify the native Windows
app, including restart and process exit behavior, before calling it complete.

## SaaS interaction trace and the local translation

| SaaS source and observed transition | UX value | Decepticon desktop contract |
| --- | --- | --- |
| `packages/product-ui/src/engagement-create-form.tsx` defines seven creation steps: engagement, scope, domain control, test access, conditions, hours and review. `engagement-wizard.tsx` saves a draft; the form resets authority confirmation when its scope key changes. | Operators can see and correct each part of the authorization before submission. | The first chat message commits a work and opens intake. The coordinator asks for missing fields in chat; a persistent RoE review panel shows normalized targets, exclusions, access, schedule, restrictions and exact approval bytes. Every edit invalidates approval. No seven-step gate before a work exists. |
| `apps/web/src/app/[slug]/bugclaw/conversational-intake.tsx` passes `presentation="conversation"` to the same `EngagementWizard`; it still uses the saved step draft and submit action. It includes recurring-check values in `authorizationKey`. `engagement-create-form.tsx` includes that key with scope and schedule in `scopeKey`, then clears authority confirmation when the key changes. | A conversational appearance does not replace the form's authorization rules. A changed recurring schedule requires a new confirmation. | Keep the desktop interview in saved chat turns. Bind every execution permission, including any future recurrence limit, to the exact reviewed RoE candidate. If a bound value changes, require a new operator approval before Start. Do not treat the SaaS wizard's conversation styling as a chat engine. |
| `engagement-roe-intake.ts` parses exact hosts and optional wildcard scope, rejects URL paths, custom ports and credentials in domain scope, and separately validates exclusions, C2 and schedule. `scope-approval-workbench.tsx` shows readiness, signed documents, ownership and next-run drafts. | Scope is a machine rule with explicit exclusions and a visible readiness explanation. | Implement the Rust RoE normalizer and shared golden vectors, then use them as the only authority. Chat extraction is a proposal. Show parser rejection, compiler warnings, the exact digest and operator approval receipt status; keep next-run drafts separate from the running approved scope. |
| `planning-conversation.tsx` renders Soundwave turns, pending question, retry, working status, jump-to-latest and a composer that changes with state. | The question remains in the conversational context while activity continues. | Project intake and execution Quantum threads into one ordered work chat. Render structured questions inline, preserve drafts and scroll position per work, and show why sending is blocked. Soundwave remains an optional planning role, not the RoE authority. |
| `run/use-decepticon.ts` hydrates from authoritative state, deduplicates run events, distinguishes user abort from transport loss, and rehydrates after a dropped stream. `run-view.tsx` places chat beside progress and a workbench. | A closed tab or lost stream does not silently end a run. | Rust service persists event sequence and run state. Tauri host reconnects or displays an uncertain run. React renders committed pages plus live events; it never infers completion from stream closure. |
| `run/console/panel-tabs.ts` keys OPPLAN, agent, research, file, findings and instrument panels. A desktop instrument replaces the previous desktop instrument while file tabs can coexist. `run-console-panel.tsx` opens browser, terminal, Ghidra and BloodHound from actual run context. | Chat remains the anchor while details open on demand. | Use one chat-centered workspace with a contextual panel. Keep per-work panel selection locally; show an instrument only when its work-scoped grant and admitted sandbox/service are live. Do not expose the SaaS observer URL or cloud tenancy route model. |
| `findings-review-workspace.tsx` refreshes rows while findings may change, opens findings, evidence and reports, flags stale cited artifacts, and supports previous/next traversal. `use-findings-navigation.ts` can return finding context or a retest draft to chat. | An observation becomes inspectable evidence and an actionable follow-up without losing place. | Rust findings projection links finding, status, evidence digest and source event. Show updates in the work panel, open evidence locally, and draft a discuss/retest message back into the same chat. Validate cited artifacts after restore. |

This is a behavior translation. SaaS billing, organization tenancy, Cloud Run
state, Next.js server actions and domain-control service are not desktop runtime
dependencies. The desktop may offer a local proof or authorization reference,
but must keep the operator approval and machine RoE enforcement boundary.

## Current preview gap and implementation order

The unmerged draft OSS desktop in PR #1365 has a `clients/desktop` Tauri window,
but current `main` has no `clients/desktop` tree. In that draft,
`src-tauri/src/main.rs` registers an `OwnedRuntime` for one manually entered
engagement. `src/app.tsx` reads signed session pages and can start a Soundwave
planning run. Findings is an explicit empty placeholder. It does not use the
new `WorkStore`, create a work from the first message, conduct Decepticon intake,
publish an approved RoE, maintain a work event stream or bind one OpenShell
sandbox. Its current shape is a preview, not the target architecture.

1. Finish durable work creation and path provisioning, then add a single-owner
   local service for work list, ordered chat and recoverable run state.
2. Implement the capability-limited intake coordinator and native operator RoE
   review/approval. Require exact-byte approval and a live policy check before
   execution.
3. Bind one OpenShell sandbox per work and serve execution, findings, evidence
   and optional instruments through that binding.
4. Replace the preview's manual engagement field with a typed Tauri work host,
   a chat-first React workspace and the contextual workbench. Add native
   Windows package and rendered flow verification.

Each stage must show its real state. A placeholder panel must not imply that
execution or findings already work.
