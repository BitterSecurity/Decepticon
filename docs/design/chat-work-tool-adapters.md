# Work-owned Quantum tool adapters

Each approved work owns one OpenShell sandbox. `WorkBinding` ties that sandbox to an exact claimed intent and generation. Its transport checks current admission before every daemon request.

The host stores the approved RoE in the work's canonical host directory. The sandbox receives the same approved bytes at `/workspace/plan/roe.json`. A work graph uses `/workspace` as its `workspace_path`; it never uses the host directory as a tool path.

`WorkToolScope` holds one `WorkBinding` and accepts only an explicit `/workspace` graph path. The work file backend and bash, browser and finding-verification factories share this scope. All four tool families reject a missing path, a host path or a nested `/workspace` path before reaching the work's daemon. The file backend retains `EngagementBackend` path mapping and the locked RoE and approval files.

Legacy API factories retain their `LocalBindingResolver` path. The work scope creates no run intent, graph or desktop Start command. The sandbox daemon still uses its current Python managed bridge; that port remains separate work.
