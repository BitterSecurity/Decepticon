# Decepticon Desktop: Web-first UI development

**Status:** Development guidance proposal, 2026-12-30. This is a reference for contributors and coding agents, not a release approval or a claim that the native application is fully verified.

## 1. Product and engineering principles

Develop the user interface in the browser first; run the native application when native behavior must be verified. Reuse the existing React renderer rather than maintaining separate browser and desktop UIs. Preserve the existing Rust core and its authorization, privacy, and state boundaries. Do not change a framework or language solely for novelty.

The design principle is **research first, reuse proven components, and compose a coherent product**. Before writing a new UI primitive, investigate the actual public implementations, examples, and source code of high-quality products and UI libraries. Choose openly licensed components where adaptation and redistribution are permitted. Customize them to the Decepticon visual identity and interaction model. Prefer proven, well-designed interactions to generic generated screens or unnecessary reinvention.

## 2. Current implementation (verified on remote `main`)

The following files were inspected on 2026-12-30. The indexed revision was `f83c6a2d747c045d6f96cb92bb9b20f73c170519`; the package manifest, README and renderer API were also reread directly from `main` and matched their blob hashes. Refresh `origin/main` before a new task.

| Layer | Existing implementation | Responsibility |
|---|---|---|
| User interface | React 19, TypeScript | Components, layout, state, accessible interactions |
| Tooling | Vite 8 and React plugin | Development server, hot module replacement, production static assets |
| Native shell | Tauri 2 (API 2.12.5, CLI 2.12.6 in the inspected manifest) | OS window, native integration and packaging |
| Product service | Rust | Authoritative application state and approved host-side functionality |
| Preview adapter | `clients/desktop/src/work-api.ts` | Explicit, development-only, tab-local sample state, never real native data |

The renderer entry point is `clients/desktop/src/main.tsx`; the Vite server binds to `127.0.0.1:1422`; the native shell loads the same Vite development URL through its `beforeDevCommand`/`devUrl` configuration. Production packages embed the built `dist` assets. A private native service remains separate from the renderer. Browser previews must remain clearly labeled and must not receive native service credentials, actual user data, or permission to execute actions.

References: [desktop README](https://github.com/BitterSecurity/Decepticon/blob/main/clients/desktop/README.md), [package.json](https://github.com/BitterSecurity/Decepticon/blob/main/clients/desktop/package.json), [Vite configuration](https://github.com/BitterSecurity/Decepticon/blob/main/clients/desktop/vite.config.ts), [Tauri configuration](https://github.com/BitterSecurity/Decepticon/blob/main/clients/desktop/src-tauri/tauri.conf.json), [renderer API](https://github.com/BitterSecurity/Decepticon/blob/main/clients/desktop/src/work-api.ts).

## 3. Development workflow and verification gates

| Stage | Environment | What it proves |
|---|---|---|
| A. Visual iteration | Vite in a desktop browser | Layout, spacing, typography, responsive geometry, keyboard/focus, loading/empty/error presentation, navigation and deterministic synthetic fixtures |
| B. Native integration | Tauri development mode, appropriate OS, isolated test data | Actual WebView rendering, window chrome, keyboard shortcuts, focus, dialogs, permitted local settings, OS lifecycle and authorized IPC error handling |
| C. Release qualification | OS-specific packaged artifact | Installer, signed distribution, launch, upgrade, reopening, resource use and functional acceptance on supported OSes |

For stage A, use the existing command from the repository root:

```bash
npm run dev -w clients/desktop
```

Open `http://127.0.0.1:1422`. Keep the dev server running during a visual iteration session. Reuse the single renderer; inspect the real DOM, take screenshots, change one thing at a time, and inspect again. Run the existing renderer checks when finishing a change:

```bash
npm run typecheck -w clients/desktop
npm run build -w clients/desktop
```

For stage B, the existing native development entry point is `npm run tauri:dev` within `clients/desktop`. Start the debug app only when the change requires it, then retain a single development window and use the frontend's hot reloading instead of repeatedly producing installers. Use the repository's documented native test procedure with non-production, isolated data. The browser and native debug app should not be confused: preview success is not proof of native compatibility. Make native verification prompt when a change crosses a platform boundary, not only at the final release.

For stage C, follow the existing `clients/desktop/README.md` platform packaging instructions and the repository verification/release policies. Windows and macOS distribution and signing remain platform-specific. Do not equate a source build or browser screenshot to a releasable package. Report each tested OS and actual artifact; leave untested paths explicitly unverified.

## 4. Research and reuse policy for visual components

1. **Define the desired interaction.** Identify the actual screen, state, navigation, keyboard behavior and visual detail being improved. Use the existing design baseline and genuine public product references rather than vague aesthetic prompts.
2. **Research actual implementations.** Inspect public demos, component documentation and the repository source. Search for specific elements such as sidebars, split panes, command palettes, chat composers, menus, dialogs, scroll areas and visual effects. A screenshot alone is not implementation evidence.
3. **Choose the smallest high-quality component.** First look for a reusable existing component in this repository. Next consider well-maintained public UI primitives or copy-in components. Prefer accessible semantics and keyboard behavior, limited dependencies, and a clear license. Do not import a whole design system for one control.
4. **Verify the source and rights.** Record the exact upstream source URL, version or commit, applicable license and any required notices. Review code and dependencies before import; do not execute arbitrary installation scripts or trust unreviewed registries. Public availability is not permission to copy. Recreate general interaction patterns without taking proprietary layouts verbatim, distinctive brand assets, private code, or paid components without appropriate rights.
5. **Adapt, do not accumulate.** Match existing fonts, tokens, spacing, colors, motion, contrast, iconography and responsive rules. Keep Decepticon's own identity. Build on existing design-system files rather than adding competing global CSS or duplicate controls. Keep motion subtle and support reduced-motion preferences.
6. **Verify with real visuals.** Compare before/after UI screenshots at representative narrow and wide layouts. Confirm focus order, keyboard access, screen reader labels, disabled/error states and dark/light behavior where applicable. The current native shell has platform-specific chrome; check real OS behavior before approval.

### High-value reference sources

| Source | Best use |
|---|---|
| [shadcn/ui components](https://ui.shadcn.com/docs/components) and [registry directory](https://ui.shadcn.com/docs/directory) | Source-owned visual components and community examples. Review each component and its terms individually. |
| [Radix Primitives](https://www.radix-ui.com/primitives/docs/overview/introduction) | Dialogs, menus, popovers, tabs, focus and keyboard behavior, with custom styling. |
| [React Aria](https://react-spectrum.adobe.com/react-aria/) | Accessible interaction and behavior primitives for complex control patterns. |
| [Awesome Tauri](https://github.com/tauri-apps/awesome-tauri) | Real-world desktop application references and integration patterns. |
| Existing `clients/desktop` design system, glass components, and avatar assets | First reuse candidate; preserve source-specific notices and attribution. |

Do not replace everything with a single component library. Select the best implementation for each requirement, then integrate it into one consistent product design system. The chosen sources are reference candidates, not blanket approval of external code, registries, dependencies, or licenses.

## 5. Why React + Vite + Tauri, rather than Next.js or a rewrite?

React has a broad component/reference ecosystem; Vite quickly serves and builds the local UI; Tauri embeds that UI in its platform WebView. The core application does not require server-side rendering to display its local shell. Next.js can be used with Tauri by exporting static assets, but server-dependent features do not fit a self-contained native shell and add an unnecessary framework layer for this task. Tauri's own [frontend guidance](https://v2.tauri.app/start/frontend/) recommends Vite for SPA frameworks. [Next.js configuration](https://v2.tauri.app/start/frontend/nextjs/) describes its static-export requirement; [Vite](https://vite.dev/guide/) documents its dev server and HMR.

Flutter is a strong option for new, mobile-first products with no existing web renderer. Dioxus is an interesting Rust-first option but would require rebuilding this UI and re-evaluating the component ecosystem. A new bundler such as Rsbuild should be considered only if measured build-time gains justify the migration. None is a required change today.

When mobile is added, reuse appropriate responsive components, design tokens and presentation contracts, but do not assume desktop windows or desktop-only capabilities translate unchanged to iOS/Android. Actual mobile device testing and distribution requirements remain separate.

## 6. Evidence and acceptance

The [December 25 Ubuntu verification report](https://github.com/BitterSecurity/Decepticon/blob/main/docs/verification/desktop-shell-ubuntu-20261225.md) already records a Vite client build of 164 ms, browser geometry and preview interactions on that particular revision and environment. This historical measurement is not a timing claim for today's application or evidence of native validation. The same report explicitly limits its browser-only validation.

Measure before replacing a working stack: cold/warm dev startup, edit-to-visible latency, clean/incremental builds, actual packaged startup and idle memory/CPU on target OSes. Compare identical screens and synthetic workloads with the same hardware, build mode and cache state. Report measured results and conditions; do not extrapolate whole-product performance from a framework microbenchmark.

For each UI task, record:

- current baseline revision and the exact UI intent;
- reference URLs and licenses for adopted external code/assets;
- renderer screenshots and relevant accessibility/interaction checks;
- typecheck/build results and their environment;
- native behavior verified, or the specific unverified native check;
- package/install verification only when it is required and actually executed.

Follow [AGENTS.md](https://github.com/BitterSecurity/Decepticon/blob/main/AGENTS.md), [the repository verification skill](https://github.com/BitterSecurity/Decepticon/blob/main/.agents/skills/verify/SKILL.md), and existing product and release documentation. This proposal never supersedes their approval or verification requirements, nor the actual product goal. Do not label a preview as a released or fully functional product.

## 7. Handoff for a new Codex session

Read this guide, the latest repository instructions, the desktop README and current source before changing UI. Work from the latest authorized base. Preserve the single renderer and design system. Research and cite real public implementations before creating a new visual component. Iterate in the browser with synthetic data, then prove native behavior at the appropriate gate and report limitations honestly. Avoid unnecessary new dependencies, framework migrations, repeated installer builds and changes to the core application's authority boundary.
