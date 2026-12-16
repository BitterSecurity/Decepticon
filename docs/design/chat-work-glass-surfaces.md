# Desktop glass surfaces

## Goal and reference

Give the chat-first Decepticon desktop the restrained glass treatment of Manul while keeping the Decepticon red palette and clear security text. In Manul, `WorkspaceSurface` and `ChatComposer` put a `SaasGlassUnderlay` behind content; `LiquiGlass` creates the refracted rim and its policy switches to a solid surface for reduced transparency, high contrast and forced colors. Decepticon already uses open-bot-avatar's glass material for specialist agents, but its rail, composer and review panel currently use CSS blur alone.

## Shapes considered

1. Add stronger CSS blur and gradients to Decepticon's existing panels. This is small but does not reproduce Manul's refraction and layered lighting, and it may lower legibility as the background grows complex.
2. Adapt Manul's MIT-licensed LiquiGlass primitive with its license, place it under only the composer and selected compact control, and retain solid CSS fallback. This provides the requested material while limiting filters and ensuring text sits above the optical layer.

Choose shape 2. Keep the primitive local to `clients/desktop/src/glass/` and preserve the upstream MIT notice. Do not copy Manul's characters, app shell or private product state. Use Decepticon color tokens, and do not let decorative layers accept pointer or keyboard input.

## Surface hierarchy

- Main chat and RoE text remain on opaque or lightly tinted backgrounds, with no refracted text.
- Composer gets one glass underlay behind the textarea and send control. The selected work item may get a compact underlay if it does not obscure its state. Avoid an optical surface for every row or message.
- The RoE candidate digest and confirmation retain a solid/high-contrast backing. The glass effect may frame the surrounding side panel but never the exact JSON or security decision.
- Respect `prefers-reduced-transparency`, `prefers-contrast: more`, `forced-colors: active` and `prefers-reduced-motion`. In these modes, use a solid panel and no animation or refraction.

## Verification

Typecheck and render a desktop viewport with the work chat, scope panel and confirmation; inspect text contrast and focus. Toggle reduced transparency, high contrast and reduced motion and verify that the surface becomes solid and focus remains visible. Check that only selected surfaces mount optical filters and that all text/buttons remain interactive. Package the native Tauri app before claiming native visual parity. This design alone grants no model, RoE or sandbox capability.
