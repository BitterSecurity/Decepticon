# Local OpenShell gateway exposure boundary

The stock launcher starts a standing OpenShell gateway during entry. The gateway holds the container engine socket, so it runs on the application network and publishes only loopback host ports. Internal services reach it by service DNS. It does not use host networking.

The committed gateway TOMLs require authentication. The stock installation has no token issuer, while its SDK client has no token by default. The launcher therefore persists an explicit loopback-scoped `DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED=1` value on first start; an operator setting of `0` remains fail-closed. A configured bearer token can be sent by the Python SDK client. This choice preserves the current local startup flow while narrowing the set of reachable clients. A local process or container on the application network can still reach the gateway under the opt-in.

Compose now requires installation secrets. The launcher generates them for onboarding and fills missing BloodHound CE values before Compose-reading commands. Installer pull paths supply render-only placeholders, and `make smoke` uses ephemeral values with teardown. Existing BloodHound CE data volumes keep their initialized Neo4j and admin passwords unless a database-aware migration changes them.

These changes protect installation defaults and network placement. They do not prove that a gateway request belongs to the active engagement. The desktop work host must bind each engagement to one admitted OpenShell sandbox and recheck that binding before target-facing operations. See the [current verification record](../verification/openshell-exposure-current-20261217.md) for measured and unmeasured paths.
