# Shared Quantum execution graph factory

## Goal and boundary

The native work host needs the same coordinator and standard specialists as the
Quantum API server. A graph factory constructs those graphs from trusted host
dependencies. It never selects a workspace, approves RoE, creates a sandbox,
starts a run or chooses a checkpoint sink.

## Shapes considered

| Shape | Consequence |
| --- | --- |
| Move the complete `Setup` registration into the runtime library | Couples the desktop host to the Quantum HTTP API and its legacy environment configuration. |
| Move coordinator and specialist graph construction into the runtime library | Each host owns its registration, lifecycle and authority; both use the same agent construction. |

Choose the second shape. `SpecialistEnvironment` owns role model assignments,
one `GraphBackend`, budget, sandbox notification and role tool capabilities.
The backend is either development state or an admitted backend; KG ingest and
the other graph tools receive the same admitted instance. `CoordinatorEnvironment`
owns its model, the specialist environment and optional ops tools. The
coordinator reads the backend, budget and sandbox notification from that one
specialist environment, so delegated roles cannot be configured for a different
work by accident.
The API binary still constructs its legacy `LocalBindingResolver`, reads its
environment and registers intake and planning graphs. The work host will later
construct these environments only from its verified work binding. No default
backend constructor is provided by this module.

## Remaining executable boundary

This refactor does not enable desktop Start. The current agent middleware still
writes event log files from graph state `workspace_path`, and the API's graph
runtime owns checkpointing. The work host must provide a protected work-owned
event and checkpoint sink and a durable thread before it can invoke a graph.
It must also repeat live work, RoE, time and OpenShell admission before every
target-facing operation. Planning graphs remain registered by the API binary;
desktop intake is a separate, tool-free path.

The registry determines the number of specialists. This factory does not pin a
count or change role membership.
