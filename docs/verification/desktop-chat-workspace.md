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

Browser, terminal and report samples are development fixtures. The work API currently has no typed report attachment. Long assistant replies use a plain text reader. No screen capture, shell, filesystem or new native authority. Notes are memory-only. Native WebView, service integration, packaging and OS behavior remain unverified.
