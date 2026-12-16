# Claimed work run input

`WorkStore::prepare_claimed_run_input` reads the protected claim before and after preparing the first Quantum input. It requires the latest RoE candidate to match the claim's candidate ID, document hash, policy hash, and approved interview turn. It verifies the candidate bytes and reads that exact completed turn through the existing bounded intake context.

The input carries the chronological user and assistant interview messages, followed by a host Start instruction to read `/workspace/plan/roe.json`. Its `workspace_path` is the sandbox-private `/workspace` used by `WorkToolScope`; the host work path stays outside graph state. The start instruction is not an RoE authorization. OpenShell admission and the approved policy remain the execution boundary.

This method does not create a sandbox, checkpoint, model invocation, or desktop Start command. The execution owner must attach the claimed work binding before invoking the graph and handle an expired or changed claim without replaying tools.
