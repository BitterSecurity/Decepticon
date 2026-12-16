# OpenShell gateway and installation secrets verification

This port starts from remote `main` at `1de0738a200c84faedb4b9333147bcadd0d837a1` and applies the source changes from PR #1350. The old review requested three fixes: default gateway admission, non-start command and installer rendering, and existing BloodHound CE volume credentials. The old head contains launcher persistence of the loopback-only unauthenticated opt-in, a root pre-run credential heal plus render-only installer values, and volume-aware password preservation. The current source port has not independently repeated the old head's live Docker gateway checks.

| Local check, 2026-12-17 | Result |
| --- | --- |
| `go test ./internal/config ./internal/openshell ./cmd` in `clients/launcher` | All three packages passed; `cmd` completed in 23.798s. |
| `python3 -m pytest -q` on five affected `tests/test_compose_*.py` files | 18 passed, one host pytest configuration warning. The network test renders Compose with all listed profiles and fixture secrets. |
| `env -i PATH="$PATH" HOME="$HOME" docker compose -f docker-compose.yml config --quiet` | Exit 1 before rendering: `LITELLM_MASTER_KEY` is required. No secret value was printed. |
| `git diff --check` | Passed after applying the old source diff to current main. |
| `bash /home/catow/.local/bin/with-build-slot docker compose -f docker-compose.yml --profile openshell build openshell-gateway` | Exit 75 before build: Windows C: 4.1 GiB free, below the 5 GiB floor; WSL 753.7 GiB free, above its 20 GiB floor. |

The Python OpenShell backend test could not run in the host interpreter because `deepagents` is absent. An existing local venv was reused with `PYTHONPATH` pointing to this worktree; import paths confirmed this worktree's `decepticon` and `decepticon_sandbox` modules, but the test skipped because the `openshell` SDK is absent. This is no Python test pass. No new venv or package cache was installed during C: pressure.

The old PR reported live gateway health and SDK admission measurements on its earlier source head. This current-main port still needs a local gateway image build, default admission and reachability checks, and a full sandbox-create handshake before it is ready for review. Podman and rootless Docker paths are also unmeasured here. The shipped gateway templates default to authenticated admission; the launcher persists a loopback-scoped unauthenticated opt-in because the stock stack has no token issuer. That narrows network exposure but does not grant per-engagement authorization. Engagement-specific OpenShell binding remains a separate work boundary.

`make smoke` was not run because it purges Docker volumes on the shared host. The current `CHAGELOG.md` is not edited by this port; merged changes are synchronized mechanically in a separate PR.
