# v2.2.2 to v3.0.0 installation boundary

v3.0.0 supports a new OSS installation. It does **not** promise that saved
v2.2.2 Python conversations, checkpoints or workspaces can be imported or
resumed in v3. The Python checkpoint to Quantum PostgreSQL migration and
failed-upgrade recovery remain under qualification in [#1254](https://github.com/BitterSecurity/Decepticon/issues/1254).

Keep the original v2.2.2 home, Compose volumes and a separate backup. Stop the
v2 stack before starting v3 because the default services use the same host
ports. Select a new home and Compose project for v3 before onboarding:

```bash
export DECEPTICON_HOME="$HOME/.decepticon-v3"
export DECEPTICON_STACK_NAME=v3
decepticon onboard
decepticon
```

Set both environment variables in every shell that runs the v3 launcher.
Do not point v3 at the only copy of a v2 home or reuse its Compose project.
There is no conversion of v3-created conversations back to v2.

The launcher has an interactive `decepticon migrate` command for selected
Python checkpoint stores. That path is experimental for v3.0.0: an installed
v2.2.2 conversation failed during checkpoint verification in release QA after
passing preflight. Do not rely on this command for an upgrade of important
data. A v3 start against an old home may require an explicit migration choice
and can refuse to start; use the isolated new-install path above. The original
v2 source files were unchanged in the measured failure, but the target
database was not qualified for reuse after that attempt.
