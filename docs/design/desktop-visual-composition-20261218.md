# Native desktop workspace composition

Status: design for the next desktop implementation slices, updated 2026-12-20. This
document defines the screen and interaction contracts. It does not claim the
current desktop preview has live intake, execution or instrument displays.

## Sources and observed behavior

The references were checked against the desktop visual baseline `5cc6b036`, Decepticon SaaS
`main` `36726ffc`, Decepticon OSS `main` `b607359c`, and desktop draft #1601
`5c264281`. The SaaS and OSS sources were rechecked on 2026-12-20 at
`36726ffc` and `a99a6d9c`, respectively. The source screens are used for
layout and interaction decisions;
the local Rust service owns Decepticon behavior. The broader architecture and
authorization rules remain in [desktop reference audit](desktop-reference-audit-20261216.md),
[stack integration](desktop-stack-integration-20261217.md), and
[work instruments](desktop-work-instruments.md).

| Reference | Exact screen behavior to retain | Current draft gap |
| --- | --- | --- |
| Desktop visual baseline shell, workspace surface and stylesheet | A compact navigation rail surrounds one mounted glass workspace. The chat stays near 750 px wide. An optional right panel is 248–292 px; Escape closes it and focus returns to its trigger. Routes supply content while the shell owns the material. | #1601 places a large engagement list beside a second framed chat surface. The active work identity and the avatar are split across its header. |
| Desktop visual baseline chat workspace and companion chat | The composer floats over a single scroll region. `useChatDock` measures its changing height so the final message remains visible. Drafts, retry, focus and saved conversation survive navigation. | #1601 measures the textarea, but the visible composer still carries a separate scope label and the chat body is a saved-message preview without an interview reply. |
| SaaS `packages/product-ui/src/run-chat-lane.tsx`, `prompt-bar.tsx`, `apps/web/.../run/run-composer.tsx` | The input is one conversational affordance. A top status stays in the chat, the dock reserves measured scroll clearance, and the composer can become a structured question or a blocked state without a second form. | The desktop lacks the question, approval and run states required to replace the scope control with an honest chat flow. |
| SaaS `packages/product-ui/src/run-workbench-shell.tsx`, `apps/web/.../run/console/run-console-panel.tsx` | A contextual workbench opens beside the conversation, resizes with pointer and keyboard, remembers width, supports focus mode and closes back to chat. Its tabs include activity, plan, agent, files, findings and available instruments. | #1601 has an engagement details drawer but no run workbench or instrument state. |
| SaaS `instrument-policy.ts`, `computer-preview.tsx`, `browser-frame-stream.tsx` | Browser, terminal, Ghidra and BloodHound are shown only from a run-bound capability snapshot. Small computer previews are view-only; saved frames are distinguished from live observation. Browser frames use bounded polling, ETags and failure state. | The desktop has no run-bound instrument observations. A decorative preview would misstate capability. |

The SaaS shared UI package is marked `private: true`. Port the necessary
interaction patterns and components into the public desktop only with recorded
source provenance and asset rights. The desktop visual baseline source and the lake
photographs require the same release check. The existing #1601 image
attributions and glass license are a starting point, not approval for other
private assets.

## Layout decision

**The desktop visual baseline is the base desktop screen and interaction reference (chosen
2026-12-20).** The user's latest decision supersedes the SaaS-first choice in
#1694. Match the reference native title bar, compact rail, single glass workspace,
chat column, floating composer, contextual panel, focus behavior and keyboard
interactions as closely as the Decepticon product allows. Use Decepticon SaaS
for Decepticon-specific views, including work progress, findings and available
instruments. The lake backdrop and glass avatars carry Decepticon's identity;
do not copy the reference companion art or brand.

The local Rust service and Tauri host supply displayed state. Do not embed a
hosted SaaS page or bring its cloud adapters into the local app. The public OSS
implementation must not publish private SaaS source or assets without an
explicit rights check. The desktop visual baseline source and lake photographs require the same
release check. Review the existing visual-baseline-first drafts for reusable work, then
verify their rendered behavior against the desktop visual baseline before treating them as complete.

At the desktop target width of 1120 px, the compact rail and an optional
context panel must leave the chat readable. The composer width follows the
chat column, not the full window. A tool view may take the available space in
focus mode; closing it returns focus and the same transcript position. Native
window resize may trigger an overlay when a side-by-side view no longer leaves
a readable chat, without turning this into a separate mobile design project.

## Screen contracts

- **Work rail.** The first action is a new conversation. A first message
   creates a durable engagement; its saved title and phase then appear in the
   rail. Switching work restores its draft, scroll position and selected
   workbench tab. The compact rail retains a clear current-work indicator and
   can expand to show names. Settings contains model and local service setup;
   it does not ask the user to define RoE before a work exists.
- **Conversation.** One ordered transcript projects committed user turns,
   Decepticon replies, structured questions, approval receipts, run status and
   specialist/tool events. Agent avatars identify the speaker or specialist;
   the selected glass characters come from the Decepticon roster, rather than
   the reference companion art. The primary Decepticon avatar stays with the chat
   identity. A failed send keeps the draft and retry action. Stream loss keeps
   committed events visible and marks the run uncertain until reconciliation.
- **Composer.** The input grows from a short bar to a bounded multiline card.
   Its only default controls are model choice, attachment/capability entry when
   available, and send/stop. It never asks for scope in an unrelated field.
   Missing target or RoE causes the coordinator to ask in chat; a pending
   structured question occupies the same composer. A blocked send names the
   reason and the next operator action. The dock measures its own height and
   reserves transcript clearance, including when the workbench changes width.
- **Approval.** A chat card opens the right RoE review panel. The panel shows
   the exact candidate revision, normalized targets and exclusions, schedule,
   restrictions and approval digest. Accept and edit actions are tied to the
   visible revision. A later message or edit invalidates the pending approval.
   Start remains unavailable until the Rust work service reports an approved
   receipt and an admitted sandbox. A saved receipt can be reopened from chat.
- **Workbench.** The closed state leaves chat dominant. During a run, a calm
   dock can show activity and available tabs without stealing focus. Opening
   progress, plan, specialist, finding, evidence or instrument retains the
   current conversation. The workbench supports pointer and keyboard resize,
   focus mode, Escape, close-button focus restoration and a saved per-work tab.
- **Instruments.** The browser, terminal, Ghidra and BloodHound entries come
   from the claimed run's work-bound instrument snapshot. Use the states in
   [work instruments](desktop-work-instruments.md): `not_installed`, `off`,
   `selected`, `starting`, `ready`, `degraded`, and `ended`. A view-only preview shows a verified
   run-bound frame or terminal result and its capture time. It never starts a
   process or grants control by opening a tab. Ghidra and BloodHound stay
   unavailable until their same-sandbox drivers exist. No host webview loads a
   target URL or a raw sandbox desktop endpoint.

## Ownership and component sketch

```text
Rust WorkStore + Quantum saver + OpenShell admission
  -> protected local Work service: work pages, RoE candidates, run events,
     findings and instrument observations, each with work/run/generation IDs
  -> Tauri Rust host: child lifetime, local auth, typed commands and events
  -> React: WorkRail | ChatLane + Composer | ContextWorkbench
```

`WorkRail` consumes work summaries and keeps only navigation state.
`ChatLane` consumes ordered work events and owns scroll position and the
floating dock measurement. `ContextWorkbench` consumes the selected work's
approved state and observations; its tab and width are local preferences.
The host API rejects cross-work or stale generation reads. React never writes
RoE authority, chooses an OpenShell identity, or turns a view into a grant.
The same work/run types remain usable by CLI, TUI and MCP.

## Delivery and verification sequence

| Slice | Observable completion gate |
| --- | --- |
| 1. Shell and chat | Match the rendered desktop visual baseline shell, rail, chat, composer and panel interactions in the OSS desktop. Add the Decepticon lake backdrop and agent identity. At 1120 × 780, compare the rendered visual-baseline and OSS screens in both themes. Verify two saved works, draft switching, panel resize and dismissal, keyboard focus, reload, reduced motion and solid-surface fallback. Record visual differences; source inspection alone does not establish parity. |
| 2. Interview and RoE | Show actual coordinator questions and exact candidate review from the Rust service. Edit after review, reject stale approval, approve, restart and reopen the receipt. No UI-only approval path. |
| 3. Run and evidence | Bind one admitted OpenShell sandbox per approved work. Observe the same run in desktop and CLI/TUI, then open a committed finding and evidence without losing chat position. Verify two-work isolation and recovery after a lost event stream. |
| 4. Instruments | Show real work-bound terminal results and browser captures first. Test view-only, stale generation rejection and stopped-runtime labels. Add Ghidra and BloodHound only after their drivers and same-sandbox service checks pass. |
| 5. Native package | Build and open the Windows Tauri package, close and reopen it, repeat the affected flow and record the artifact path and actual result. A Vite browser preview or mock service is not this gate. |

Existing desktop drafts remain unqualified until their screens and interactions
are compared against the desktop visual baseline, their Decepticon-specific views are checked against
SaaS, and the native package is verified. Review each draft's behavior before
deciding whether to merge or close it.
