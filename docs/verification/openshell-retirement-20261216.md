# OpenShell engagement sandbox retirement

Status: draft [PR #1412](https://github.com/BitterSecurity/Decepticon/pull/1412) for [#1394](https://github.com/BitterSecurity/Decepticon/issues/1394). The default Python runtime is unchanged.

## Root cause and invariant

`LocalBindingResolver` removes an old cache entry and closes its transport when
the approved RoE changes, but never deletes the old OpenShell sandbox. Its cache
mutex is released before sandbox creation, so concurrent resolves may provision
different policy generations. The existing binding label includes the policy
and approval hashes; after process restart it cannot identify every sandbox
owned by one work. Closing a transport does not stop an RPC or background job
that already passed admission.

For one canonical work path, a replacement must not become active until every
older owned engagement sandbox has been deleted and its disappearance observed.
An uncertain list or deletion result blocks admission. A sandbox without
provable work ownership is never deleted automatically.

## Design

Use an opaque work-owner label, distinct from the existing exact binding label,
on engagement sandboxes from creation. Serialize policy read, gateway
reconciliation, retirement, creation and final policy read under a per-work
lock. Authenticated workspace-scoped paginated gateway listing is the durable
inventory after restart. Close cached old transports before deletion; wait for
the observed sandbox to disappear before provisioning the new generation.
Reject ambiguous legacy engagement sandboxes without an owner label with an
operator-visible sandbox name. A failed retirement stays closed and retries
from a fresh gateway observation on the next resolve.

The design compared this lifecycle with a fixed sandbox name per work. A fixed
name leaves deletion races, in-flight execution and legacy ownership unresolved.
The two independent design candidates converged on the lifecycle above.
Candidate B supplied the base; candidate A added a final RoE reread and
explicit fail-closed handling for policy churn. A cross-family judge was not
available under the session's inherited-model pstack settings.

## Verification still required

Source includes ownership, inventory-identity and creation-label regression
tests. A deterministic fake gateway exercises two stale generations, delayed
deletion acceptance, unrelated/public-web preservation, a failed deletion
wait, and gateway-only reconciliation re-entry. Rustfmt and
`git diff --check` passed. The affected Cargo check was
attempted through `scripts/dev-rust.sh --focused` and returned exit 75:
Windows C: had 3.8 GiB free, below the shared coordinator's 5 GiB minimum;
WSL had 750.9 GiB free. No compile or test pass is claimed.

Concurrent full resolver tests with a fake gateway, and an isolated live OpenShell
rotation with a running background job are still required. The current machine
has no running OpenShell gateway. No real gateway result is claimed.
