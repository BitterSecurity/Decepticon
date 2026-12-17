# Desktop RoE context verification

Code head `e6750f97` stacks on desktop RoE card #1529. Backend contract is draft #1535. The desktop host captures the displayed completed turn and latest candidate when the card opens. Save sends `draft`, `expected_turn`, and `expected_candidate` to the local service. A conflict keeps the entered fields and requires another visible transcript review.

## Local checks

| Check | Result |
| --- | --- |
| `npm run typecheck -w clients/desktop` | Passed at `e6750f97`. |
| `cargo fmt --all --check` in `clients/desktop/src-tauri` | Passed at `e6750f97`. |
| `bash ~/.local/bin/with-build-slot cargo test --manifest-path clients/desktop/src-tauri/Cargo.toml roe_tests` | Deferred with exit 75. Windows C: 4.9 GiB free against a 5 GiB gate; WSL: 750.6 GiB free. No test result is claimed. |

## Rendered desktop flow

Ego Lite at 907 × 700 used a local mock of Tauri `invoke` on the Vite desktop screen. This checks the rendered React flow and requests sent to the mock, not the native Rust host or the real service.

1. The first Save used turn `turn-1` and no prior candidate. A second Save after editing used candidate `candidate-1`, version 1, and returned candidate version 2.
2. An externally added completed `turn-2` caused Save to return a simulated 409. The edited client `Acme unsaved` remained in the form, and Save stayed disabled. The new turn's full user and assistant text appeared inside the stale card above **Use reviewed context**. After that explicit action, Save used `turn-2` and candidate version 2.
3. An external candidate edit caused another simulated 409 without a new turn. The edited client `My retained edit` remained, and Save stayed disabled until explicit review. The next Save used the external candidate version 4.

At 907 × 700, the new turn review box occupied viewport y=276 to 421 and **Use reviewed context** started at y=431 before the action. Screenshot: `C:\Users\catow\Pictures\Screenshots\decepticon-roe-cas-visible-turn-review-desktop-20261217.png`.

Native integration remains pending. Re-run the focused Cargo test and packaged Windows create, stale Save, and native approval flow when the shared build slot admits a build. The browser mock does not prove the Rust host request body or native dialog behavior.
