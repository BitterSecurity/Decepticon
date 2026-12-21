# Unit 2 authenticated execution-intent HTTP contract

## Goal and boundary

Expose the existing immutable execution-intent transaction through the shared
authenticated Work HTTP service. The POST records an intent and its pending
reconciliation seed. The GET reads the current stored intent. Neither route
contacts OpenShell, schedules reconciliation, or creates a sandbox.

This is architecture unit 2. Admission routes and external reconciliation stay
in later verifiable units.

## Data shape

The request body is the existing `StartExecution` domain input. It contains the
client request ID and the exact approved candidate, turn, operator action, RoE
digest, and policy digest. It contains no timestamp and no sandbox image.

The response is an `ExecutionIntentView` with the intent ID, Work ID, client
request ID, exact approval references and digests, product-owned pinned image,
and creation time. It excludes the Work owner nonce because that value is a
host-owned resource-ownership secret, not client state.

The Work service owns an optional, already validated `PinnedSandboxImage` in
its typed configuration. The binary parses `DECEPTICON_OPENSHELL_IMAGE` once at
startup. A nonempty invalid value fails startup. An absent value leaves intake
and read-only Work flows available, while execution-intent POST returns the
stable `503 execution_not_configured` response without mutating WorkStore.

## Compared shapes

### A. Service-owned typed configuration, accepted

- Add the optional validated image to Work service state.
- Keep existing constructors source-compatible and add explicit configured
  constructors for the production binary and tests.
- Pass the same typed value to loopback TCP and OS-user local transport.
- Call `claim_execution_intent` only after configuration is present.
- Let GET read a stored intent independently of current image configuration.

This gives the trusted product configuration one owner, keeps environment
parsing at the process boundary, and makes POST replay and GET recovery work
after configuration changes.

### B. Request-owned image or WorkStore-owned environment, rejected

Putting the image in JSON would let an untrusted client influence the trusted
runtime selection. Reading the environment inside WorkStore would mix process
configuration into durable domain logic and give TCP, local attach, and tests
different hidden inputs. Both variants split ownership and are rejected.

## HTTP contract

```text
POST /v1/works/{work}/execution-intents
GET  /v1/works/{work}/execution-intents/current
```

POST returns `201` for the first exact claim and `200` for an exact replay only
if the service can distinguish them without weakening the atomic store API.
Otherwise both successful idempotent claims may return `200`; the response body
is identical. This status detail must be decided by behavior tests before GREEN.

Stable failures are `400 invalid_input`, `404 not_found`, `409 request_conflict`,
`409 needs_attention`, `412 authorization_not_live`, and
`503 execution_not_configured`. Authentication runs before body processing or
mutation. Unknown JSON fields are rejected by `StartExecution`.

GET returns the stored view or `404 not_found`. It must not create an intent,
change reconciliation state, read environment configuration, or contact an
external service.

## Verification contract

Behavior tests drive the public HTTP surface and inspect durable WorkStore
state. They cover unauthenticated POST, absent configuration, exact creation and
replay, changed replay, missing and present GET, and stable error mapping. The
RED commit must fail because the routes do not exist. The GREEN commit must pass
the focused Work service test without adding any OpenShell dependency or call.

The implementation owner must compare the result to this sketch. Any deviation
stays visible here with its rationale and accepting reviewer.
