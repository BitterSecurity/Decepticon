# Saved desktop browser captures · local verification

Proposed change on `feat/desktop-browser-frames`, stacked on repeat runs (`549c9227`). A successful Obscura screenshot emits typed metadata and the run writer reads the PNG from the same admitted work sandbox only after a read-only provider instance check. The protected index stores event and bytes in one transaction. The Browser view displays a pinned PNG with a clear saved label and no input controls.

The sandbox daemon has a dedicated `evidence/browser/` read route with no-follow path walking and a 4 MiB bound. General Finding evidence retains its 1 MiB bound. The run keeps at most 16 frames. A rejected frame records an unavailable observation; an invalid run claim still stops the writer.

## Verification

- Python browser contract/provider tests: pending rerun at this head.
- Python bounded evidence tests: pending rerun at this head.
- Desktop TypeScript check: pending rerun at this head.
- Cargo formatting: pending rerun at this head.
- Focused Rust compile/test: build slot exited 75; Windows C: 0.1 GiB free (5 GiB required), WSL: 746.3 GiB free. Native behavior remains unverified.
- Desktop rendered Browser preview: pending.

No live OpenShell + Obscura run has been measured. The preview contains synthetic layout data only.
