# LM Studio first-response route, 2026-12-28

Base: `origin/main` at `07b2fa689be8b2578caf5533ab03fbccb828bf46`.
Related: [#1649](https://github.com/BitterSecurity/Decepticon/issues/1649),
[#2093](https://github.com/BitterSecurity/Decepticon/issues/2093),
[#1494](https://github.com/BitterSecurity/Decepticon/pull/1494),
[#2047](https://github.com/BitterSecurity/Decepticon/pull/2047).

## Cause and boundary

The launcher onboarding probe accepts a host-side `127.0.0.1` fallback for
`host.docker.internal:1234`. The LiteLLM container instead calls the configured
`host.docker.internal` address on the Docker bridge. A server bound only to
loopback can therefore pass onboarding and fail its first proxy request.
The default LM Studio CLI bind is `127.0.0.1`; [LM Studio documents the bind
setting](https://lmstudio.ai/docs/cli/serve/server-start) and its
[Serve on Local Network option](https://lmstudio.ai/docs/developer/core/server/serve-on-network).

The new start check runs **inside the actual LiteLLM service** after Compose
readiness and before the engagement start marker. It checks `/v1/models` and
the configured model ID. It does not send an inference request or alter the
user's local model server. LM Studio's [JIT loading](https://lmstudio.ai/docs/developer/core/headless)
can list downloaded models that are not loaded yet, so a listed ID establishes
route visibility, not a successful generation.

## Measured local checks

- A synthetic `/v1/models` HTTP server bound to `127.0.0.1:12349` returned
  `host_http=200`. A disposable `postgres:17-alpine` Docker bridge container
  with `host.docker.internal:host-gateway` printed `container_exit=1` and
  `Connection refused` for the same endpoint.
- The same synthetic server bound to `0.0.0.0:12349` returned `host_http=200`;
  the same container printed `container_exit=0`.
- With locally cached `ghcr.io/bittersecurity/decepticon-litellm:2.2.2`,
  `DECEPTICON_TEST_LMSTUDIO_BRIDGE_IMAGE=ghcr.io/bittersecurity/decepticon-litellm:2.2.2 go test ./cmd -run TestLMStudioContainerRoute -count=1 -v`
  passed. The actual Python probe rejected the loopback-only fixture and
  accepted the bridge-reachable fixture (2 bridge subtests passed).
- `go test ./... -count=1` from `clients/launcher` passed all packages.

No LM Studio server was listening on `127.0.0.1:1234` in this environment,
and `host.docker.internal` did not resolve from the WSL host. The real LM
Studio model response and published v3 launcher remain unverified here.
These results do not close #1649: the published latest release is still
v2.2.2, and its post-release telemetry criterion is outstanding.
