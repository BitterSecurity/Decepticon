# LiteLLM runtime identity

The bundled LiteLLM process runs as a non-root UID. The v3.0.0 release
Dockerfile moves the Prisma CLI and schema engine to
`/opt/decepticon-prisma`, and the generated config and home are private to
that UID under `/tmp`. Verify a pulled image by its versioned digest before
making a claim about its contents; the mutable `:latest` tag is not that
evidence. The image and Compose health checks use `/health/readiness`.

Default Compose starts the LiteLLM container as root and runs an inline copy of
`config/litellm_compose_start.py`, so an install needs no extra file. Compose sets
`HOME=/tmp/decepticon-home`. If the selected runtime UID cannot traverse
`/root`, the wrapper sets `/root` to mode `0711` and leaves `/root/.cache`
unchanged. It then drops supplementary groups, GID, and UID to
`DECEPTICON_LITELLM_USER` and execs `/app/litellm_startup.py`. The runtime
process is that non-root user. `docker inspect` still reports the Compose
user as root, so inspect user is not the runtime UID. Read the process UID
from `docker top`.

On Linux, `decepticon start` and the Makefile select the invoking user's
`UID:GID` so private `0600` Claude and Codex credential files remain readable.
For a direct `docker compose` launch, set the same value before starting:

```sh
export DECEPTICON_LITELLM_USER="$(id -u):$(id -g)"
docker compose up -d
```

If the launcher or opscontrol daemon will also manage that Compose project,
record the same value in `$DECEPTICON_HOME/.env`. Those processes reload the
file for each Compose call, so a shell-only override does not change their
runtime identity.

The value must contain two positive numeric IDs. A direct Compose launch with
an unreadable private credential file fails at startup with an error naming the
credential environment variable. Do not change a host credential file to a
world-readable mode to make it mountable. The Compose mounts are individual,
read-only files; they do not expose the rest of the host CLI configuration
directory.

The single-file bind mount has two existing limits. An atomic host CLI login
replacement leaves the running container attached to the old inode. A proxy
OAuth refresh is held in process because an atomic rename of the mounted file
fails with `EBUSY`; after a restart, the provider may reject the old refresh
token. Refresh persistence and host replacement visibility without exposing
whole credential directories are tracked in
[#1404](https://github.com/BitterSecurity/Decepticon/issues/1404).

The Linux UID mapping is measured with Docker. Rootless Podman can remap a
non-root container UID to a subordinate host UID; private credential access
under that user namespace still requires a measured Podman flow before it is
claimed as supported. The fallback `/dev/null` mounts remain optional when a
subscription provider is not selected.
