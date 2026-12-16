# Claimed work run owner

`WorkRunOwner` accepts a protected `ClaimedWorkRun`, one work sandbox resolver, and trusted graph settings. It attaches the claimed sandbox, prepares the approved chat input, builds the admitted Quantum graph, opens the protected checkpoint, and invokes the graph with bounded event recording. It supplies an explicit recursion limit rather than changing process defaults.

An outer guard marks only the claimed generation for attention if setup or invocation fails. On task cancellation, its Drop handler schedules that update while Tokio remains alive. A process exit is recovered by `mark_interrupted_claims` at the next work-server start. The guard closes the OpenShell transport when execution ends. The observed invocation has its own event writer guard and commits `ended` only after successful graph and event completion. A retry inspects the stored state; it cannot replay this claim.

Cancellation during sandbox creation can leave that isolated sandbox in OpenShell before a transport exists. Its protected work identity remains the same; a later operator action must inspect it, and this owner does not delete it or replay the claim.

This component does not create an operator intent or claim, configure model or OpenShell settings, run inline on the desktop request pipe, or expose Start. The work host must spawn it after an authorized request.
