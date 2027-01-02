# Group Rust tool-output safeguards

Base: `0eb638485dd4d461b9970067f0a6ae4ca3f42f7c` on the
`refactor/repository-layout` integration branch. The public v3.0.0 release
is unchanged.

## Ownership and behavior boundary

`injection_detector` scans attacker-influenceable tool text and neutralizes
chat delimiters. `untrusted_output` uses that verdict to wrap primary tool
results and optionally record a high-risk audit event.
`prompt_injection_shield` applies the secondary wrapper for other tools.
The pinned `agent.rs` builder and Blue builder consume those middleware through
their existing `crate::...` modules. `kg_context` also consumes the detector's
neutralizer. The three source files now live under `crates/agent/src/tool_output/`;
`src/lib.rs` retains the old public Rust module names with `#[path]`.
The directory is named `tool_output` because the proposed `policy` boundary
in the repository architecture owns pure scope and authorization rules; these
modules use Quantum Harness middleware and one can append an audit record.

The ten `include_str!` references in those files still resolve to the same
recorded patterns, cases, tool lists and policy text after adjusting only
their relative paths. The moved production source has no statement, type,
constant or middleware-order change. One line was rewrapped by rustfmt.
`Cargo.toml`, `Cargo.lock`, the Work graph inventory/manifest/pin and the
included asset bytes are unchanged. No new crate, persistence format, API,
scope or authorization behavior is introduced.

## Verification

The base's focused Rust library test binary passed three detector tests,
three secondary-shield tests, two primary-output tests, two real agent builder
tests and the canonical Work graph pin test: 11 total. The builder tests run
the Quantum graph with a synthetic tool output and verify that the appropriate
wrapper and system policy reach the model. Test source and compile input were
the base integration tree.

The candidate compiled its own Rust library test binary and passed the same
eleven tests. Rust formatting passed, as did eight Cargo workspace ownership
tests, three target-map tests and two Docker COPY input-filter tests. Static
comparison found only ten adjusted `include_str!` paths and one rustfmt line
wrap in the three moved files. All ten paths resolve to the same files as the
base. `git diff --check` and the four updated documentation links passed.
An independent review found that the initial physical `src/policy/` name
conflicted with the architecture's pure scope and authorization boundary.
After renaming it to `src/tool_output/`, all three module files remained
byte-identical to that initial candidate and all ten embedded asset paths
still resolved. The eleven Rust focused tests, formatting, eight workspace
tests, three target-map tests, two Docker-filter tests and documentation link
checks passed again on the renamed local candidate.

The first workspace-test invocation failed because this machine has Rust 1.100
installed but no default toolchain. It passed with `RUSTUP_TOOLCHAIN=1.100`.
The base Python environment lacked pytest; the two Docker-filter tests passed
with the repository test virtualenv. A duplicate base Rust recompilation was
interrupted after the first three tests passed; its abort is not counted as a
passing build or test suite.

The candidate was rebased onto integration commit
`81c42a903c38a8dcc8e2a9b50f0605c22344e0e4` after the model-selection
grouping merged. The package map and target tree retain both independent
groups. On the rebased source, the eleven focused Rust tests passed again;
formatting, eight workspace tests, three target-map tests, two Docker-filter
tests and five model/tool-output documentation links passed. All 60 Work graph
inventory files plus Cargo manifest, Cargo lockfile, inventory record,
manifest record and pin were byte-identical to this integration base. The
three moved Rust files still differ only in `include_str!` relative depth and
one rustfmt line wrap; `lib.rs`
adds only their three `#[path]` aliases to the base's model grouping.

Exact-head hosted CI, complete Rust suite, product images, Compose startup and
installed TUI remain separate integration checks. Local focused tests do not
establish them. No model action, public image push or release publication is
part of this source grouping.
