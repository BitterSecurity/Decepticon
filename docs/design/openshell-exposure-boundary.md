# Local OpenShell gateway exposure boundary

The stock launcher starts a standing OpenShell gateway during entry. The gateway holds the container engine socket, so it runs on the application network and publishes only loopback host ports. Internal services reach it by service DNS. It does not use host networking.

The gateway serves TLS and authenticates callers by client certificate. `generate-certs` creates the CA, the certificates and the sandbox signing keys on first start, and Compose copies only the client bundle to the server. A process or container that can reach the gateway but has no client certificate is refused. Anything that can read the client key has full control of the gateway.

Compose now requires installation secrets. The launcher generates them for onboarding and fills missing BloodHound CE values before Compose-reading commands. Installer pull paths supply render-only placeholders, and `make smoke` uses ephemeral values with teardown. Existing BloodHound CE data volumes keep their initialized Neo4j and admin passwords unless a database-aware migration changes them.

These changes protect installation defaults and network placement. They do not prove that a gateway request belongs to the active engagement. The desktop work host must bind each engagement to one admitted OpenShell sandbox and recheck that binding before target-facing operations. See the [current verification record](../verification/openshell-exposure-current-20261217.md) for measured and unmeasured paths.
