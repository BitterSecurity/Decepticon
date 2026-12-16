# Work execution graph

`build_work_graph` accepts a `WorkToolScope` made from one claimed work's admitted `WorkBinding` and model settings supplied by the trusted work host. It uses the shared Quantum coordinator and specialist factory. Eligible specialists receive work-bound file, bash, and finding verification tools according to the shared role contract. Browser tools are present only when the host supplies a nonempty provider. The graph uses `RuntimeEventsOnly`, so it does not write the legacy host event file.

The work sandbox has its own `/workspace`. The caller must set that exact value in the graph's `workspace_path`; the tool scope checks it on each tool call. The host canonical work path remains the separate source of RoE and admission state.

This builder does not create a claim, provision a sandbox, open a checkpoint, invoke a model, or expose Start. Public web, Neo4j, opscontrol, and sandbox background notifications are not connected. The native host must own those decisions and the bounded event writer before execution.
