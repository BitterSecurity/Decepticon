# v3 cutover inventory, 2026-12-27

Source inspected at `765378296fa02d0c843be632bc2d4f42d3cc25d0`.
This is an inventory, not release qualification.

| Boundary | Observed state | Next proof |
| --- | --- | --- |
| Source Compose | `langgraph` uses `decepticon-quantum-agent` and starts `decepticon-quantum-server`. | Build the exact image and exercise the installed CLI and TUI against it. |
| Public v2.2.2 | Its tagged Compose uses `decepticon-langgraph` and starts `langgraph dev`. The published digest manifest lists `decepticon-langgraph:2.2.2@sha256:dfebfd8b01cab108abd66ce83b0ba30c4fbc43d3334b53c3504021f6640811cb`; `docker buildx imagetools inspect` returned that digest. The Quantum image has no `2.2.2` tag. | Install from the public installer, preserve synthetic data, then upgrade with candidate artifacts. |
| Installer | `scripts/install.sh` resolves the latest published release and downloads its Compose. | Verify downloaded hashes, image digests, and actual process identity. |
| Draft #2003 | Contains backend changes and separate launcher/TUI rewrites. The draft says its new clients are not used by installed artifacts. | Extract backend units only after comparing against main and testing the production path. |
| #2027 and #2028 | Both edit the same three files to share a BHCE test environment lock. #2027's exact head passed 31 focused tests with eight threads locally. #2028 recorded a parallel baseline failure and a passing full Rust test run; it was closed as a duplicate of #2027. A separate parallel lib failure is tracked in #2031. | Finish local full-suite diagnosis, then review #2027 before merging. |
| #2025 | Adds unattached diff-scope tools. Its Rust Quantum check failed on the BHCE race. | Recheck after the lock fix; unattached tools alone do not prove live role parity. |

The [v3 parity scoreboard](../v3-parity.md) leaves role parity, client flows,
OpenShell policy, checkpoint migration, rollback, and release artifacts open.
Issue #1254 is closed but those product gates remain unverified. No RC tag or
deployment is justified by this inventory.
