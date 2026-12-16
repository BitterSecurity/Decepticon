# Chat work Start

The desktop host sends one explicit `run_start` after the operator has inspected and approved the current RoE candidate. The child responds `preparing` immediately. A child-owned task checks model credentials, OpenShell health, pinned sandbox image and policy options before creating a durable run intent. The store verifies the exact displayed candidate ID and digest, latest chat sequence, approval and authorized window. It then claims one generation and invokes the shared Quantum graph through `WorkRunOwner`.

The work server keeps the task handle until shutdown. `run_start_status` reports the current process's preparation receipt; `run_observe` is the durable run and event history. A lost response never triggers an automatic retry. The renderer keeps the request marker and requires inspection before another Start. The checkpoint already writes the unique graph invocation marker; Start does not write a second one. A failed claim moves the exact intent to attention. Restart marks interrupted claimed generations for attention.

The browser demo has no Start implementation. Native model and OpenShell settings still come from the host environment. A standalone settings screen and native installer validation remain separate work.

Shape and conflict rejections from the child are returned as a finite `rejected` Start receipt, even when no preparation was registered. The UI can distinguish them from a lost transport response. It keeps observing a durable `pending` intent until it becomes claimed or requires attention, then uses the run event cursor for the remaining history.
