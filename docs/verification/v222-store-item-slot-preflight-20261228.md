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

The test-only commit `1538b662d` reproduced the field loss under the shared
Cargo build slot. The focused unit test exited 101 and reported
`Item BUILD must retain the source class and slot fields` (0 passed, 1 failed).
The corrected code at `210b7f8cc` passed the same unit test (1 passed), the
official and malformed Item CLI refusal test (1 passed), and the complete
migrator package suite (12 unit and 9 integration tests, 0 failed). The CLI
test also checks that the official and malformed source bytes remain unchanged.

A separate direct CLI run used a disposable copy of all seven stopped official
source files at `/tmp/pcm-item-pr2095-2li3Xn/source`. The built helper exited
1 with `store.pckl contains unmapped data; migration refused before target
writes`. All seven SHA-256 lines matched before and after; the SHA-256 of the
sorted manifest was
`846b5964cab5bc4839e2c1e68af83aedf5770a3a976e432fea408830de17c20f`.
The target URI pointed at an absent loopback PostgreSQL service. This proves
the local prewrite refusal path, not a PostgreSQL row conversion or a packaged
launcher upgrade. `rustfmt --check` and `git diff --check` passed. Exact-head
hosted checks must be read separately and do not replace installed recovery
tests.

## Quantum Agent 0.0.5 rebase

After #2086 merged, this branch rebased without conflict onto Decepticon
`main` `30c70fdff3889ec14736b073bd3583a26469c95d`. The migrator now uses
the exact Quantum Agent 0.0.5 Git commit
`99b31c2fd208fe1a0698f0816fdffe507bca2af3`. Under the shared focused
build slot, its full package suite passed again: 12 unit and 9 integration
tests, 0 failed. The official Item unit and the official plus malformed Item
CLI tests are included in those counts.

The rebuilt helper then refused the same stopped seven-file source before
target connection with the `store.pckl contains unmapped data` error. All
seven SHA-256 lines matched before and after. The sorted manifest SHA-256 was
again `846b5964cab5bc4839e2c1e68af83aedf5770a3a976e432fea408830de17c20f`.
The source and compact logs remain in `/tmp/pcm-item-pr2095-2li3Xn`.
`rustfmt --check` and `git diff --check` passed. The release changelog gate
currently requests the separate mechanical Merged-status correction for #2086;
this PR does not edit another PR's status.

## Post-#2084 main rebase

After #2084 merged, the branch rebased onto Decepticon `main`
`a36d5efa0fbb098f66b4102348706a70a45f9628`. The migrator source,
integration test, and binary fixture patch SHA-256 remained identical before
and after rebase:
`933a176179284555c2215981d40b41d8b389c7926bdd7df89f5d84bd54ddd59b`.
The full focused migrator package test passed again under the shared build
slot: 12 unit and 9 integration tests, 0 failed. The rebuilt helper refused
the stopped seven-file source before target connection with the same
`store.pckl contains unmapped data` error (exit 1); seven source SHA-256 lines
were identical before and after, and the sorted manifest SHA-256 remained
`846b5964cab5bc4839e2c1e68af83aedf5770a3a976e432fea408830de17c20f`.
The compact rerun receipts are in `/tmp/pcm-item-pr2095-2li3Xn`.
