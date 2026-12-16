# Work graph observation policy

The shared Quantum graph factory builds the coordinator and standard specialists from one `SpecialistEnvironment`. That environment now owns a typed `GraphObservationPolicy`.

`LegacyWorkspaceFile` retains the API server's existing `/workspace/events.jsonl` middleware and summarization file hook. Existing direct agent builders also use this policy. `HostOwnedRunLedger` omits both host file writers from every graph built by the shared factory. Quantum graph events and the summarization middleware's runtime progress events remain available to the protected work event bridge.

The desktop execution owner must select `HostOwnedRunLedger` when constructing its work graph. This policy does not itself authorize a run, create an OpenShell sandbox, attach a checkpoint or expose Start. The existing work claim, admission and bounded event writer remain separate required boundaries.
