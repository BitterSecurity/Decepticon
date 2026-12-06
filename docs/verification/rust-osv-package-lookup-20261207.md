# Rust OSV package lookup prerequisite

This change adds a standalone Quantum Harness `cve_by_package` tool for the
planned `detector` and `exploiter` plugin graphs. No plugin graph registers it
yet, and the default Compose service remains Python. It does not complete
[issue #1261](https://github.com/BitterSecurity/Decepticon/issues/1261).

## Source contract

The Python source is `tools/research/cve.py::lookup_package` and
`tools/research/tools.py::cve_by_package`. Both implementations POST
`{"version": ..., "package": {"name": ..., "ecosystem": ...}}` to
`https://api.osv.dev/v1/query`, with an 8-second request timeout and a
5-second connection timeout. `ecosystem` defaults to `PyPI`. The response is a
JSON string with `package`, `version`, `ecosystem`, and `ids`. Each OSV
vulnerability contributes its primary ID, then any unique `CVE-` aliases in
source order. HTTP, transport, and invalid-JSON failures yield an empty `ids`
array. A clean package and an unreachable OSV API therefore look the same to
the caller, as in Python.

The [OSV query API](https://google.github.io/osv.dev/post-v1-query/) can
return `next_page_token` when results exceed a page or the server's processing
window. The Python tool reads only the first page; this Rust prerequisite
preserves that behavior. Pagination and a way to distinguish incomplete or
failed lookups need a separate compatibility decision before release parity is
claimed.

## Local verification

On the task branch based on `a7c18310caa5347fd0df6d7e66bf1fe64dd6fb4b`,
using the shared focused build slot and the existing Cargo target:

- `cargo +1.100 test --manifest-path runtime/quantum-agent/Cargo.toml --locked research::package::tests --lib`: 2 passed, 290 filtered. A loopback OSV fixture checked the POST body, ordered ID extraction, failure behavior, and the `detector` Harness tool-call boundary with `GenericFakeChatModel`. The Harness wrapped external OSV content in `untrusted_tool_output` tags.
- `cargo +1.100 clippy --manifest-path runtime/quantum-agent/Cargo.toml --locked --lib -- -D warnings`: passed on the final source.
- `cargo +1.100 fmt --manifest-path runtime/quantum-agent/Cargo.toml --all -- --check` and `git diff --check`: passed on the final source.

No live OSV request, real model run, Docker build,
or CLI/TUI flow was exercised for this isolated tool. The remaining six-graph
dependencies and startup-only Quantum API registration boundary are listed in
the local architecture inventory for #1261; none are represented as complete.
