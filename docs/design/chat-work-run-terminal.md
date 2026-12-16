# Durable work run completion

A successful Quantum invocation must leave a terminal run status that the desktop can reopen. The current claimed state otherwise becomes `needs_attention` when the work server restarts.

Two shapes were considered. Updating the run state and appending a status event in separate writes leaves a crash gap. A single SQLite transaction can require the exact claimed generation and its v10 invocation marker, then update the state and append a completion event before commit. The work store owns this transaction.

`WorkCheckpoint::invoke_observed` calls the terminal transition only after the graph returns, the observation writer drains, and the claim remains current. Its abort guard stays armed until the transaction commits. An earlier failure marks the claimed generation for attention. A duplicate, stale, or never-started invocation cannot append a completion event.

Quantum may return from an interrupted graph without an invocation error. The event projector treats root and nested interrupts as nonterminal and sends the claimed generation to attention. An empty interrupt list does not block completion.

This transition does not start a desktop run or validate OpenShell execution. A later host must still construct the admitted graph and binding before it invokes this method.
