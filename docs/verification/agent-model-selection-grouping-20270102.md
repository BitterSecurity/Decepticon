# Group Rust model-selection source

Base: `0eb638485dd4d461b9970067f0a6ae4ca3f42f7c`, the integration commit
that incorporated the `crates/agent` relocation. This module grouping is a
separate change on top of that source move.

## Ownership and compatibility

The embedded role catalog and provider preference reader feed route validation.
The route validator consumes the authenticated LiteLLM inventory when that mode
is selected. Provenance records the chosen role chains. These four modules now
live under `crates/agent/src/models/`. `src/lib.rs` retains the previous public
Rust module names with `#[path]`, including the exact unit-test path used by the
inventory's child-process proxy check. Model output limits and the Quantum
model-call middleware remain in their original modules. This is an internal
source grouping, not a new crate, model catalog copy or provider behavior change.

The four embedded JSON `include_str!` references in the moved role catalog
module were adjusted for the new source depth. The catalog JSON, Cargo manifest
and lockfile, binary names, and all 64 files used by the Work graph inventory
or the Go/Rust role catalog comparison are byte-identical to the base.
The entire `crates/agent` source tree is byte-identical to the pre-rebase
candidate. The base integration tree contains the same agent source as the
relocation PR head, so its measured Docker/TUI result applies to the base,
not to this candidate.

## Local verification

| Check | Base | Candidate |
| --- | --- | --- |
| Rust model-name-filtered lib tests, including child proxy probe | 53 passed | 53 passed |
| Rust role catalog lib tests | 20 passed | 20 passed |
| Work graph canonical pin and unsupported stored pin | 1 passed | 1 passed |
| Python model catalog parity | 22 passed | 22 passed |
| Rust formatting | — | passed |
| Repository target-map tests | — | 3 passed |
| Pinned and shared catalog source byte comparison | — | 64 unchanged |
| Diff whitespace check | — | passed |

After rebasing onto the integration commit, Rust metadata and formatting,
the 53 model-name-filtered tests, 20 role-catalog tests, one canonical pin test,
the 22 Python catalog tests, three target-map tests and the byte comparison
were repeated successfully. The Rust tests used the compiled candidate test
binary whose crate sources were checked byte-identical across the rebase;
hosted CI must still compile and run the final PR revision itself.

The candidate's full Rust library test binary compiled and began its 1,469
tests. The run was interrupted after numerous passing cases to release the
shared local Cargo build slot for another qualification. It is **not** counted
as a full-suite pass. Binary targets, complete hosted CI, Docker images,
Compose startup and TUI are pending on the final PR head. No release artifact
or public image was published.
