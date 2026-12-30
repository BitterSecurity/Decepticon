# Desktop chat and workspace

The design worktree starts at `acad7025`. A second fetch at `52db1818` showed only README changes under the desktop client. The change pairs chat with a resizable viewer. Select the sample report card to open Findings without changing conversations. Use the divider or its arrow keys to resize. Escape returns focus to the conversation.

## Components and provenance

- [Base UI Tabs 1.10.0](https://www.npmjs.com/package/@base-ui/react/v/1.10.0) (MIT, Material-UI SAS). The tabs entry point provides keyboard handling, panels and measured indicator position. The transition uses desktop motion tokens. [Radix Tabs](https://www.radix-ui.com/primitives/docs/components/tabs) and [React Bits Pill Nav](https://reactbits.dev/components/pill-nav) were alternatives.
- [react-resizable-panels 4.28.2](https://www.npmjs.com/package/react-resizable-panels/v/4.28.2) (MIT, Brian Vaughn). Group, Panel and Separator supply pointer and keyboard resizing without an extra UI kit. Keep both packages' MIT notices with distributions.
- Reuse the existing MIT-licensed LiquiGlass underlay and fallback policy in clients/desktop/src/glass. A second refraction engine would duplicate that work. [liquid-glass-react](https://github.com/rdev/liquid-glass-react) and [ybouane/liquidglass](https://github.com/ybouane/liquidglass) were considered only as references.
- [Canvas](https://openai.com/index/introducing-canvas/), [AI Elements Artifact](https://ai-sdk.dev/elements/components/artifact), the supplied screenshots and the SaaS ComputerDesktop informed the document handoff and dock. No code or graphics were copied from those references.

## Verification scope

Run npm run dev -w clients/desktop and open http://127.0.0.1:1422 in Chromium. Use synthetic data only. Open Engagement tools, switch to Terminal, close with Escape, then open Access review from chat. Verify the Findings heading, expand and resize, and check wrapping at 1360 and 840 px. Create an engagement and check temporary Notes through edit, read, close and reopen. Switch Day, Dusk and Night.

npm run typecheck -w clients/desktop and npm run build -w clients/desktop passed on Linux, including shell marker and welcome still checks. Vite warned about unresolved daybreak-lake and midnight-lake WebP paths.

Browser, terminal and report samples are development fixtures. The work API currently has no typed report attachment. Long assistant replies use the same restricted Markdown viewer as Notes. No screen capture, shell, filesystem or new native authority. Notes are memory-only. Native WebView, service integration, packaging and OS behavior remain unverified.

## Markdown review

Starting with 6d31229f, compare the sample report card on a new chat with a synthetic long reply in a separate engagement. The example card stays out of existing chats. The reader and Notes preview use [markdown-to-jsx 9.12.2](https://www.npmjs.com/package/markdown-to-jsx/v/9.12.2) (MIT, Evan Jacobs, see the package LICENSE). The React entry provides table and fenced code support without a separate plugin or a syntax highlighting bundle. The packaged source map contains src/react.tsx and src/parse.ts. Alternatives reviewed include [react-markdown](https://github.com/remarkjs/react-markdown) and [AI Elements Message](https://ai-sdk.dev/elements/components/message). Renderer bundle change was 109.96 to 143.54 kB gzipped.

Chromium with reduced motion, 1360 × 830 and 760 × 800, synthetic tab storage only. Open the sample report, return to a saved chat and open the response card. Both surfaces rendered a two-column table and fenced JSON. In the narrow layout the document widths equaled their scroll widths (194 and 276 px). The code scrolled locally. The card cleared the composer at the end of the transcript. A Markdown image, link, raw img and iframe produced no active media, anchors, external requests or page errors. Typecheck, build and both shell checks passed with the same two background warnings. No native or service integration was attempted.

## Search in the engagement sidebar

Baseline `a0eaca52`. The existing engagement title list is filtered in memory. No additional message history, filesystem or service calls are used for search. [ChatGPT history search](https://help.openai.com/en/articles/10056348-how-do-i-search-my-chat-history-in-chatgpt) informed the keyboard shortcut and [shadcn Sidebar](https://ui.shadcn.com/docs/components/sidebar) the inline field. [Base UI Input 1.10.0](https://base-ui.com/react/components/input) reuses the existing MIT dependency. Its Input and Field.Control implementations forward the native search input ref. The list stays visible without a second popup. Existing Lucide icons, rail motion and theme tokens supply the rest.

Linux Chromium with eight synthetic titles at 1280 × 790 and 760 × 760. With the workspace open, Ctrl+K focused search. Two matches for "access" were navigable with ArrowDown and Enter. In reduced motion, an empty result followed by two Escape presses cleared the query and closed the sidebar with the Browser tab still visible. A case-insensitive single match opened with Enter. Day, Dusk and Night were exercised. The narrow Night overlay originally showed chat text behind results. The opaque overlay applies only when the expanded sidebar overlaps the workspace. Native shortcut routing is unverified.

## Review progress and evidence

Baseline `29aa8bae`. [AI Elements Task](https://ai-sdk.dev/elements/components/task) and [Plan](https://ai-sdk.dev/elements/components/plan) informed the disclosure and checklist. Reused [Base UI Collapsible](https://base-ui.com/react/components/collapsible) and Tabs from the installed 1.10.0 MIT package. Collapsible measures its panel for the transition. Reduced motion skips the height animation. Only existing tool outputs get a disclosure, initially open. Questions, budget and status remain visible. No change to work-api or the native service.

On an empty Chromium preview expand Sample plan, open Access review, follow Account directory to Evidence and return using View finding 02. Focus moves to the source heading and back to the correct citation. Plan shows the four checks. ArrowRight inside report navigation changes only the inner tab. Escape closes the workspace and restores the chat card. Tested at 1280 × 840, 760 × 740 with Night and reduced motion, and 760 × 560. Adjusted the transcript mask to prevent text showing through the companion. All report data in this walkthrough is synthetic.

The unmodified intake-regression.html synthetic renderer test passed, including readiness, error recovery, paused events and stale responses. Restored the Engagements navigation landmark and hid collapsed history via CSS to keep the existing work-switching path available. The browser test uses an in-memory fixture and provides no native verification.

## Composer and draft templates

Baseline `c742c15f`. [AI Elements Prompt Input](https://ai-sdk.dev/elements/components/prompt-input) and [its action menu source](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/prompt-input.tsx) informed the insert flow. Used the installed MIT [Base UI Menu 1.10.0](https://base-ui.com/react/components/menu) for focus restoration, collision handling, keyboard navigation and transition states. The dropdown is anchored above the entire field. It appends editable text to the existing draft, without submitting it, opening files or providing execution controls. Browser field-sizing takes precedence over the prior ResizeObserver fallback where supported.

In Chromium, type a two-line draft at 1280 × 800, open the sample report, and narrow to 760 × 640. The bottom controls now share one row, saving 36 px. Escape in Draft templates preserves the report and returns focus to the input. Review scope preserves text and places the caret after Assets. Shift+Enter inserts a newline. A 30-line draft scrolls inside the field. An empty draft keeps Send disabled. Use End and Enter in the keyboard-opened menu to append Draft report. No native OS or backend changes.

Typecheck, desktop build, shell checks and intake-regression.html passed. After the menu addition pushed the initial JS to 566.31 kB, lazy Markdown loading reduced it to 481.25 kB plus 86.69 kB on demand. The synthetic reader case passed again with no external requests or page errors. Two existing lake asset path warnings remain.

## Chat status presentation

Baseline `0dee7d00`. The [AI Elements Confirmation](https://ai-sdk.dev/elements/components/confirmation) and [Context](https://ai-sdk.dev/elements/components/context) patterns informed grouping. This renderer only displays questions, options and response modes. It has no approval or answer controls. The [Base UI Meter](https://base-ui.com/react/components/meter) implementation in the existing 1.10.0 MIT package supplies the accessible percentage and fill. The readiness indicator uses the existing Lucide loader following the [shadcn spinner](https://ui.shadcn.com/docs/components/spinner) pattern, with reduced-motion support. No new dependencies.

Linux Chromium, synthetic events only. Check a multi-option question, a 70 percent usage record, a specialist reply, a paused event with a time-window reason and pending readiness. Verify the current pause appears once, historical pauses remain in the log and the readiness icon is static under reduced motion. The error view retains the existing retry callback. The unmodified intake-regression.html suite passed for failures, successful retries, state isolation and single-flight reads. Typecheck, build and both shell checks passed. The two existing background asset warnings remain. Native integration and packaging were not exercised.

## Returning to a workspace

Baseline `8c040dda`. React's [chat state guidance](https://react.dev/learn/preserving-and-resetting-state#preserving-state-for-removed-components) and [Base UI Tabs](https://base-ui.com/react/components/tabs) informed the work-keyed view state. Reviewed Base UI TabsPanel's mount behavior and the [AI Elements Artifact header](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/artifact.tsx). No new dependencies. A view stores the active tab, panel visibility, notes mode, report section and selected response identifier in component memory. Reading offsets are separate per work and document. Report content is resolved from the currently selected conversation. A missing response never falls back to the sample report.

In Chromium, use two synthetic engagements A and B in a fresh tab. Open a long response in A, scroll the report to 210 px, open Notes and preview a Markdown draft. Reopen Report, switch to B and confirm no document or draft from A appears. Edit a different draft in B. After returning to A the report offset was 210 px. Notes reopened in read mode, B remained in edit mode and browser-style back navigation restored A. Closing A's panel did not close B's. Reload cleared the drafts. No external requests or page errors were observed in this scenario.

## Draft starters and sample walkthrough

Baseline `dc742cd7`. Reviewed AI Elements [Suggestion](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/suggestion.tsx) and [Attachments](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/attachments.tsx), plus [Base UI Button](https://base-ui.com/react/components/button). Reused the composer templates, native buttons, existing report card and Base UI Collapsible. The suggestions wrap at narrow widths. No copied source or new dependency. Reviewed [AutoAnimate 0.11.0](https://www.npmjs.com/package/@formkit/auto-animate/v/0.11.0) (MIT) and excluded its removal animation because it can reinsert old messages during work changes.

Chromium at 1330 × 890 and 760 × 620 with reduced motion and Night. Select Review scope, replace the draft and open Access review. The offline sample replaces the composer with Back to draft. Check the sample browser and Evidence links. Escape restores card focus and Back to draft restores input focus with the original text. Verified nested tab arrow keys, finding-to-evidence navigation, and focus on return. The synthetic intake regression, typecheck, build and shell checks passed. The two existing lake asset warnings remain. Captures in the session include original1360.png (pre-workspace), homeview.png, exampleview.png, examplebrowser.png, evidence.png and exampletight.png. Browser preview only.

## Comparing companion workflows

Baseline `ebd48c85`. Rechecked upstream through `cc9e62b1`. Only the desktop README changed upstream under the desktop client. The supplied Dots desktop and mobile captures are the visual references. The following comparison uses the public product pages and guides. Image search descriptions were secondary evidence. Some original media including the Meta desktop image and Grok cloud computer image were inaccessible. No signed-in product or remote computer was used.

| Reference | What the product supports | Desktop decision |
| --- | --- | --- |
| [ChatGPT Dots](https://openai.com/index/introducing-dots/) | A computer that can be opened during a conversation | Keep the chat visible next to an initially wider workspace. Present the browser as a window on a desktop when space permits. Keep the report itself full width. |
| [Muse](https://ai.meta.com/muse/) | Conversation on desktop and phone with permission-sensitive actions | Distinguish user and assistant messages by contrast and shape. Keep recorded questions in context. Keep the offline example distinct from the user's composer. |
| [Claude Duet](https://claude.com/resources/articles/claude-duet) | Inspect a browser and take over during a task | Support inspection through links from the sampled browser to the exact finding. Omit takeover controls because the preview has no computer session. |
| [Grok Bot 101](https://grok.com/guides/bot/grok-bot-101) | A persistent desktop with applications and a terminal | Reuse a common frame and tool dock across browser and terminal. Keep per-work notes and reading state in memory, with no implied shell or cloud persistence. |

### Dock and motion choices

- [React Bits Dock](https://github.com/DavidHDev/react-bits/blob/main/src/ts-default/Components/Dock/Dock.tsx) (source SHA-256 prefix `c22727d1dbf6`, MIT + Commons Clause). Includes a toolbar, menus and portals. Excluded because of the additional licensing condition and features beyond tab selection.
- [Magic UI Dock](https://github.com/magicuidesign/magicui/blob/main/apps/www/registry/magicui/dock.tsx) (MIT, `6455194f89c6`). Uses mouse distance, bounds measurements and springs to change dimensions. Fixed targets fit the narrow workspace more reliably.
- [shadcn Tabs](https://github.com/shadcn-ui/ui/blob/main/apps/v4/registry/new-york-v4/ui/tabs.tsx) (MIT, `e1df6e2f95ec`) wraps Radix. Retained Base UI 1.10.0 for roving focus and measured indicators. Its TabsPanel can leave an inert panel mounted during transitions. Select the active panel after mount.
- [Motion mini](https://motion.dev/docs/animate) 15.0.4, MIT, copyright 2024 Motion B.V. Reviewed the [native animator](https://github.com/motiondivision/motion/blob/main/packages/framer-motion/src/animation/animators/waapi/animate-elements.ts) and package entry point. Imported only motion/mini. Locked motion, framer-motion, motion-dom and motion-utils at 15.0.4 with integrity hashes. Installed with lifecycle scripts disabled. Retain their LICENSE.md notices in distributions. The main JS increased from 158.06 to 161.30 kB gzipped. No motion when reduced motion is requested or native animation support is absent. Only the entering panel animates. No extra copy of a previous engagement is retained.

### Browser checks

In Chromium, open the offline report and switch to Browser. Toggle the split size twice and choose Recovery contacts. Verify finding 02 receives focus, open its source and return. Repeat with Day 1460 × 920, Dusk 1140 × 800 and Night 760 × 624. Widths changed from 799 to 992 px, 614 to 718 px and 338 to 300 px respectively. The narrow view keeps the report navigation visible when scrolling. Captures include Daymirror.png, Duskmirror.png, Nightreport.png and wide-night.png. The previous browser layout is in examplebrowser.png from the preceding review.

Observed the native animation calls in Chromium. Both opacity and translation ran for 220 ms on visible, active panels. Switching to Terminal after enabling reduced motion created no new panel animations. Nested tabs, keyboard focus return, intake-regression.html and work-specific draft and 210 px reading offset restoration passed. Typecheck, web build and both shell checks passed with the same two unresolved background warnings. No backend or native validation.

## Reading long conversations

Baseline `05e7daef`. The supplied mobile capture shows a round arrow above the composer. The supplied Dots desktop capture shows activity beneath the character. On desktop the welcome skink retains its verified still asset and original size. Active conversations use a smaller portrait above a visible state label to free more space for reading. A sample review identifies itself. The native status is derived from existing UI state.

- Reviewed [AI Elements Conversation](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/conversation.tsx) (Apache 2.0, SHA-256 prefix `d7ac46f1e7bc`) and [Prompt Kit ScrollButton](https://github.com/ibelick/prompt-kit/blob/main/components/prompt-kit/scroll-button.tsx) (`904706281d2d`, license unconfirmed, reference only). Both use a distance-aware control. [use-stick-to-bottom](https://github.com/stackblitz-labs/use-stick-to-bottom/blob/main/src/useStickToBottom.ts) (MIT, `d54c00211a00`) has its own scroll, wheel, selection and resize handling. The desktop already measures a glass overlay and scroll padding. Retained one observer and used the installed [Base UI Button](https://base-ui.com/react/components/button) (1.10.0, MIT), Lucide ArrowDown, WorkGlassUnderlay and native scrolling. The control unmounts at the bottom and returns keyboard focus to the log on activation.
- Reviewed AI Elements [Tool](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/tool.tsx) and [Task](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/task.tsx) (Apache 2.0, `5b520e0c3379` and `cc9fb7138ded`). Reused ActivityDetails with Base UI Collapsible. Only adjacent results share an expanded disclosure. Questions, pauses, specialist replies and budgets keep their positions. A result has no inferred success badge. No code was copied or dependencies added.

Chromium checks use synthetic desktop events in a temporary fixture. Scroll to the start of a long chat, type a three-line draft and verify the reading position stays at the start. Activate Jump to latest message with Enter. Verify that the log receives focus, the draft remains intact, the distance to the end is below 8 px and the button disappears. Repeat with Night and reduced motion. Insert three adjacent sample results, including a truncated specialist result, followed by a question and a pause. Toggle the group with Space and Enter. Confirm all three outputs return in order and the truncation warning is still visible.

Passed at 1080 × 820 and 812 × 720, with a separate 1080 × 1080 grouping fixture. The first screenshots showed the button could cover the last visible line, so the log mask and keyboard scroll padding now reserve clear space while detached. Rechecked both themes and disclosure states. Captures in this session include baselinechat-state.png, group-open-chat.png, group-close-chat.png, readerNight.png and exampletight.png. The intake regression page, sample draft return, typecheck, Vite build, shell marker and welcome still checks passed. Both existing background path warnings remain. No real execution, OS or installer testing.

## Moving evidence into editable notes

Baseline `444a91ad`. The [Canvas](https://openai.com/index/introducing-canvas/) editing workflow and [Claude Artifacts](https://support.claude.com/en/articles/17153992-what-are-artifacts-and-how-do-i-use-them) informed the separate reading and editing surfaces. Reviewed Vercel AI Elements [Artifact](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/artifact.tsx), [Sources](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/sources.tsx) and [Inline Citation](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/inline-citation.tsx) (Apache 2.0, SHA-256 prefixes `6e5017f85105`, `1454af3ac2c5`, `c7dc2a67386b`). Keep actions adjacent to their sources and accessible by keyboard. The [Tiptap bubble menu](https://github.com/ueberdosis/tiptap/blob/main/packages/extension-bubble-menu/src/bubble-menu-plugin.ts) (MIT) requires an editor selection model. Base UI Toolbar would manage focus but require separate text formatting logic.

Selected [GitHub Markdown Toolbar 2.2.3](https://github.com/github/markdown-toolbar-element/tree/v2.2.3) (MIT, copyright 2017–2018 GitHub, Inc., preserve the package LICENSE). Checked the published dist/index.js, SHA-256 prefix `1f8dd41b8288`. No runtime dependencies. Installed with lifecycle scripts disabled and locked the integrity hash. Loaded only on editing. The package uses native text insertion and falls back to a bubbling input event. Six controls are exposed, including explicit button roles because some element callbacks omit the base role assignment. No image or link insertion controls. Existing Markdown restrictions apply to reading notes. The sample's null draft key is separate from all work IDs. Sample evidence adds a heading, source, quote and suggested next step. A long response can be appended to the current work's draft. Neither action writes files or changes the source message.

In Chromium at 1250 × 850 and 760 × 748, add the first sample source, type a line, bold the selected text, move to Italic with ArrowRight, then append the second source. Verify both quotes in Read mode. Switching back to Edit and closing and reopening the workspace preserves the draft. Reload clears it. Repeated using the toolbar's fallback insertion path with Enter. The initial toolbar accessibility check exposed missing roles. The reader test also exposed scroll-to-top on activation because panel scroll padding conflicted with the sticky action. Applied a margin to focusable document tables instead. Captures in this session include notes-sources.png, notes-edit.png, notes-read.png and notes-small.png.

The two-work test restored the report offset to 210 px both after appending and after switching work. No draft crossover, external requests or page errors in that test. The existing intake regression, review flow, typecheck, web build and both shell checks passed. Direct build-time guards removed sampled browser and report content from the compiled JS (checked four fixture strings). Main JS is 160.25 kB gzipped. The lazy toolbar is 4.46 kB gzipped. Existing lake background warnings persist. Browser UI validation only.

## First message and compact workspace

Baseline `49eecaaf`. Checked origin/main through `69289573`. The previous greeting, example report and bottom input competed for attention. The empty state now puts the verified mascot and greeting above one glass input. Templates sit directly below it. The development walkthrough is a separate text action, with the attachment treatment reserved for messages. After the first message the input returns to the lower edge. The same composer and draft state serve both layouts.

Reviewed [shadcn Empty](https://github.com/shadcn-ui/ui/blob/main/apps/v4/registry/new-york-v4/ui/empty.tsx) (MIT, SHA-256 prefix `54f529ccf72c`), AI Elements [Prompt Input](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/prompt-input.tsx) and [Suggestion](https://github.com/vercel/ai-elements/blob/main/packages/elements/src/suggestion.tsx) (Apache 2.0, `cf43baf5baa4`, `0703d777b415`). Used the centered hierarchy, growing input and adjacent draft buttons with existing components. The narrow variant keeps all options visible without horizontal scrolling. [liquid-glass-react 1.1.1](https://www.npmjs.com/package/liquid-glass-react/v/1.1.1) (MIT) uses SVG displacement passes, browser detection and mouse movement tracking. Kept the existing LiquiGlass underlay, optical edge tokens and contrast fallback. No new dependency or source copy.

Chromium captures before and after include home-before.png, start-Day.png (1320 × 840), start-Dusk.png (1030 × 760) and start-Night.png (760 × 580). The first 760 × 580 split had 31 px of vertical overflow. After changing to three compact controls at small composer widths, the same split had zero vertical and horizontal overflow. Checked multiline draft insertion, focus after Escape, sample evidence, switching to the bottom dock on the first tab-local message, and reduced motion. Typecheck, web build, shell marker and mascot checks passed with the existing two lake path warnings. No native or release checks.

The nested Report and Evidence navigation checks and the unchanged synthetic intake regression also passed.

## Finding a prior engagement

Baseline `5465f1ce`. The [ChatGPT search guide](https://help.openai.com/en/articles/10056348-finding-your-chats-projects-and-files-in-chatgpt) describes sidebar search across available content. Here the scope stays limited to the loaded titles. No message content or files are fetched for search. Reviewed [cmdk](https://github.com/pacocoursey/cmdk/blob/main/cmdk/src/index.tsx) (source SHA-256 prefix `3ca0e6168683`) and [shadcn Toggle](https://github.com/shadcn-ui/ui/blob/main/apps/v4/registry/new-york-v4/ui/toggle.tsx) (`28ae7d727308`). Kept original list order and the existing Base UI Input. Used [Base UI Toggle](https://base-ui.com/react/components/toggle) 1.10.0, MIT, for the pressed state and keyboard interaction. The count reflects only matching works with the existing needs_attention state.

[highlight-words-core 2.0.0](https://www.npmjs.com/package/highlight-words-core/v/2.0.0), MIT, copyright 2015 Treasure Data. Retain its LICENSE in distributions. Checked the exported ESM source, literal escaping, Unicode boundaries and TypeScript declarations. No runtime dependencies. Installed with lifecycle scripts disabled and the integrity hash locked. Render matched ranges as React text nodes and marks. Normalized, case-insensitive words may occur in any order. Show full titles and localized creation dates while filtering. Main JS increased from 160.31 to 162.00 kB gzipped.

Chromium at 1330 × 860 and 790 × 705. A synthetic set of eight titles returned five for review access and three with Needs attention only pressed. Tested reverse order, Korean words, a literal [EU], the no-match state, single-result selection, arrow keys and Enter. Rapid Ctrl+K and Escape after selection originally left the old query in place. Focus now moves on expansion or immediately on an open sidebar. Escape clears the query, then the filter, then closes the rail without closing the workspace. Checked compact and expanded sidebar behavior with reduced motion. Session captures include history-before.png, search-day.png, search-filter.png, compare-search.png and search-night.png. Typecheck, web build, shell checks and the unchanged synthetic intake regression passed. Existing lake path warnings remain. No native or backend validation.

The two-work browser fixture restored the 210 px reader offset, the correct notes mode and independent drafts after switching.

## Approval preview and shared glass

Open the sample report from a fresh Vite session. The approval group describes
the requested export, scope, format and simulation boundary. Tab to Deny or
Allow once and press Enter. Focus moves to the receipt. Escape and reopen
to start a new sample. There is no execution callback, file write, persistent
grant or approval for a real work item.

Adapted [assistant-ui ApprovalCard and receipt-focus](https://github.com/assistant-ui/assistant-ui/tree/c6c05dc5812fbda4c0acb6af3a122e4fc6f50ac8/packages/ui/src/components/react/assistant-ui/elements)
(MIT, notice in clients/desktop/src/approval/LICENSE). The renderer uses React's
layout effect and existing Base UI buttons. The upstream focus hook checks for
a removed control before focusing the receipt. Omitted the permanent grant and
execution states. Also evaluated [AI Elements Confirmation](https://github.com/vercel/ai-elements/blob/3f8282d135ca36a51120a3400c9ff5e12bc1dc51/packages/elements/src/confirmation.tsx)
(Apache-2.0). Its AI SDK tool states and shadcn primitives add unnecessary
coupling to this offline example.

The split shares the existing glass underlay, with a fading header and a
transparent panel edge. Retain the resize handle and solid reading surface.

Linux Chromium before/after, Day 1330 × 890, Dusk 1100 × 760 and Night
760 × 660 with reduced motion. Initial narrow layout pushed decisions below
the dock. After scrolling the sample on split layout, card widths measured
350, 350 and 268 CSS pixels respectively with both buttons above the dock.
Enter on Allow once (Day/Dusk) and Deny (Night) focused the receipt and
triggered zero browser requests. Closing and reopening reset the sample.
Typecheck, build, shell markers and synthetic intake regression passed.
The two existing lake asset URL warnings remain. No native validation.
