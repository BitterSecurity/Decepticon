# Workspace scene photography

The desktop day habitat uses an original generated landscape (`habitat-overcast-shore.webp`): an overcast shore with distant muted mountains, sand, and water. The land is lightly cooled and desaturated so the day scene stays closer to a cool blue-gray sky. It is Decepticon scene art created for this shell. Viewing it makes no external image request.

# Companion art

**LiquiGlass (MS Choi 2026-12-26):** optical underlay only on the habitat workspace shell (`WorkspaceSurface`), the Manul desktop composer bar (`chat-workspace.tsx`), and the welcome `Decepticon` identity pill (`data-paw-rest`). Not on toolbar, window caption, rail, atmosphere switch, or welcome card.

The welcome screen shows only `decepticon-motion/still.png` (transparent felt skink; SHA256 `4f0dd06c…8834c`, byte-identical to Manul `src/assets/brand/decepticon-motion/still.png`). No body text or in-app logo on the raster. MS Choi’s `desktop-welcome-skink.png` store reference is a screen capture for appearance only — do not bundle it. `decepticon-motion/*.webp` motion sprites are not used on the welcome screen. `npm run build` runs `scripts/verify-welcome-still.mjs` on the packaged still asset.

# Workspace lake photography

The desktop bundles the same two lake backgrounds as Decepticon SaaS. These photographs retain their stock-photo licenses and are not relicensed under the source-code license. They are served from the local app bundle; viewing them makes no external image request.

- `daybreak-lake.webp`: Quang Nguyen Vinh, “Calm Lake near Mountains during Sunrise”, Tuyên Quang, Vietnam. [Photo](https://www.pexels.com/photo/calm-lake-near-mountains-during-sunrise-6346489/) · [Pexels license](https://www.pexels.com/license/).
- `midnight-lake.webp`: Alexandro Fernandez, “Moonlight illuminates mist over a dark lake”, Dinkey Lakes, California. [Photo](https://unsplash.com/photos/moonlight-illuminates-mist-over-a-dark-lake-Q8t3xiUspGY) · [Unsplash license](https://unsplash.com/license).

Both files are the 3840-pixel-wide WebP derivatives from `decepticon-saas/apps/web/public/scenes/`, checked against SaaS `origin/main` at `36726ffcc8d918c50f6c661b612bca8c92d4c7b9` on 2026-12-17. Their source dimensions and processing are recorded in the SaaS `apps/web/public/scenes/ATTRIBUTION.md`.
