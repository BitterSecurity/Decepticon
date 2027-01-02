# External interface evidence

[Layout index](README.md) · [Version policy](versions.md)

This register separates interfaces visible in the OSS source from compatibility
that an independently versioned consumer has demonstrated. The first source
audit used `origin/main` at `157230ef` and the integration branch at
`2f967365` on 2027-01-02 UTC. The table describes paths in the revision
containing this file; the old audit SHAs are historical, not a claim about the
current branch heads. A route, package name or format version alone does not
establish a supported consumer combination. Record the exact source and
consumer revisions when qualifying a later release.

| Surface | Current source and consumer | Cross-version evidence and limit |
| --- | --- | --- |
| Offline workspace backup V1 | The [Python writer](../../../scripts/workspace_backup.py), [Rust writer](../../../crates/backup/src/bin/workspace_backup/offline/manifest.rs) and [fixed manifest](../../../contracts/backup/workspace-v1.json) share a file format. | [PR #2543](https://github.com/BitterSecurity/Decepticon/pull/2543) compared the v3.0.0 source reader with the current Rust writer and the reverse pairing, including exact manifest bytes and a synthetic Linux file tree. The v3.0.0 and current Python scripts have the same Git blob, so they are one implementation. This is an offline file test, not an installed-product or HTTP API test. |
| LangGraph-compatible HTTP on port 2024 | The [Go transcript reader](../../../clients/launcher/internal/engagement/transcript.go) and [TUI thread reader](../../../clients/tui/src/utils/threadStore.ts) consume Thread responses. The [source Compose](../../../docker-compose.yml) starts the Rust server on the historical service name and port. | The [runtime contract](../runtime-contract.md) describes current callers. No independently released HTTP client against a separately released server is qualified by the repository-layout work. Do not infer that test from a shared source revision. |
| `/dc/v1` HTTP | The [Rust routes](../../../crates/agent/src/dc_v1.rs) are mounted on the server and have [server tests](../../../crates/agent/tests/dc_v1.rs). `GET /dc/v1` reports `default_path: false`. | [ADR 0021](../../adr/0021-expose-dc-v1-beside-compatible-api.md) and [ADR 0022](../../adr/0022-expose-remaining-dc-v1-operations.md) remain proposed. Go and TUI still use the compatible routes. No independent external consumer or published API/SDK compatibility matrix has been verified. |
| Python `decepticon`, `decepticon-core` and `decepticon-sdk` | The [Python library guide](../../library-usage.md) describes factory and plugin-author imports. The 3.0.0 [Decepticon](https://pypi.org/project/decepticon/3.0.0/), [core](https://pypi.org/project/decepticon-core/3.0.0/) and [SDK](https://pypi.org/project/decepticon-sdk/3.0.0/) distributions are published to PyPI. | The [SDK export tests](../../../packages/decepticon-sdk/tests/test_sdk_api_stability.py) protect source names, but no separately versioned Python host was qualified by this layout work. The Rust [product image](../../../containers/quantum-agent.Dockerfile) installs Rust binaries and Markdown skills, not the Python entry-point loader. Publishing a Python SDK version does not establish that its plugins run in the Rust product server. |
| Model catalog inputs | [schema.py](../../../model-catalog/schema.py) validates the public catalog and product overlay; the [generator](../../../model-catalog/generate.py) produces proxy and TUI data. | [Reader comparisons](verification.md#model-data-compatibility) show that a v2.2.2 reader rejects the later overlay and a v3.0.0 reader rejects 40 earlier string-cost records. `schema_version: 1` alone cannot promise either direction of compatibility. A separate SaaS consumer revision has not been tested here. |
| `@decepticon/streaming` | The [npm package](../../../clients/shared/streaming/package.json) is imported by the TUI. | Source imports and a package version do not prove that an external installation consumes it. Preserve its name and exports until external consumers and published package history are checked. |

The internal Rust modules, Go source paths, private Python names, database tables
and draft files are implementation or local-data boundaries. They do not become
public SDKs because another source file imports them. The [saved-data rules](data.md)
and [package ownership](packages.md) still govern changes to their readers.

For a separately maintained service, pin an actual OSS release, source commit or
image digest and name the specific HTTP, package or file contract it consumes.
Record that consumer's own version and test the older consumer against the new
provider with synthetic success, error, pagination, stream and authorization
cases appropriate to that contract. Keep the service's deployment version and
private account, organization and billing code in its own repository. Until a
particular pairing passes, record it as unverified rather than expanding the
supported API list.
