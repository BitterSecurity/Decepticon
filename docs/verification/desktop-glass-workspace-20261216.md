# Native desktop glass workspace · local verification

This visual change sits on the proposed desktop Browser stack (`#1454`). It changes React presentation and CSS, not work, RoE, run, or OpenShell authority. The screen uses Manul's compact rail, one inset rounded workspace, centered chat, and optional context surface as a visual reference. SaaS's conversation with an optional workbench informs the composition. The Decepticon palette and existing MIT-licensed glass specialist avatars remain distinct.

## Measured here

- `bash /home/catow/.local/bin/with-build-slot npm run build -w @decepticon/desktop` passed after `npm ci --workspace @decepticon/desktop --include-workspace-root=false --no-audit --no-fund`: TypeScript check and Vite 8.3.5 production build, 84 modules.
- Ego Lite at 1536 × 864 rendered the new-work welcome, a synthetic work conversation, the optional details panel, scope review, and Browser preview. Browser preview was clearly labeled synthetic and exposed no live input controls. The scope review opened in the context surface; Escape closed it and returned focus to the initiating button.
- Screenshots: `C:\Users\catow\Pictures\Screenshots\decepticon-glass-workspace-initial-1536-20261216.png`, `decepticon-glass-workspace-details-1536-20261216.png`, `decepticon-glass-workspace-roe-1536-20261216.png`, and `decepticon-glass-workspace-final-1536-20261216.png` in the same directory. The last screenshot includes the final glass coordinator rail icon.

The preview uses synthetic browser-only data. It does not measure a live model, OpenShell sandbox, Obscura capture, or packaged Tauri executable. The existing Rust and native checks for the underlying Browser stack are recorded in its own verification document.
