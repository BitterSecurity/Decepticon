# Published v2.2.2 store Item preflight

The published v2.2.2 `DiskBackedInMemStore` wrote a stopped, synthetic
`store.pckl` with one `langgraph.store.base.Item`. The 400-byte file is copied
from `/tmp/decepticon-v222-data-preservation-20261228/item-only-writer/.langgraph_api/store.pckl`
into the migrator's test fixtures. Both files have SHA-256
`c1128e811bcdf75468589aede3fe960fdb06d05da891acdf2fc354e89399ea5e`.
The fixture contains the namespace `("qa", "profile")`, the key
`"user-defined"`, a small JSON object, and two distinct timestamps. It contains
no credential or user installation data.

`python3 -m pickletools` shows protocol 2 with `NEWOBJ` for the Item class and
`BUILD` state `(None, slot_dict)`. The five slot keys are `value`, `key`,
`namespace`, `created_at`, and `updated_at`. The old Rust `apply_build` kept
only tuple element zero, so it lost every Item field. A plain dictionary
substitute would also lose the class identity.

The new decoder retains the Item class and validates the five slots, the
namespace and key against the enclosing store map, the JSON value, and both
timestamps. Nonempty `store.pckl` remains unsupported by `migrate` and `verify`.
The prewrite guard must still refuse it before any PostgreSQL connection or
target table write. This unit does not copy Item rows, preserve timestamps in
PostgreSQL, import vectors or retry counters, or certify post-start mutations.

## Verification

Pending focused Rust and CLI checks on the exact PR head. This section will
record the red and green results, source hashes, exit codes, and any limits.
