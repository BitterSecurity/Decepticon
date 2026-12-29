# OSS distribution and client boundary

Status: proposed distribution contract for the Rust and Quantum Agent switch.
The runtime completion gates remain in [GOAL.md](../../GOAL.md) and
[the migration design](rust-quantum-migration-design.md).

## User contract

An OSS user installs Decepticon with Docker and Docker Compose already
available. One versioned installation provides a host `decepticon` command,
the matching configuration, and the images required for the default path.
`decepticon onboard` collects the model credentials; `decepticon` starts the
stack and opens the interactive TUI. The user does not select or install
individual runtime images. A background start and noninteractive commands use
the same installation and backend.

The host command is the **CLI**: it owns installation updates, onboarding,
start/stop, status, diagnostics, and automation-friendly commands. The **TUI**
is the interactive client. The **agent server** owns execution and persisted
state. These are code and process roles, not a requirement for three published
Docker images or three product versions. Both clients use the same authorized
server API and Engagement identity; neither runs a second agent runtime.

## Current path (2026-12-29)

| Step | Current artifact | User-visible action |
|---|---|---|
| Install | `scripts/install.sh` or `scripts/install.ps1` | Download the release-pinned Compose/config files and verified Go launcher; pull Compose images with the `cli` profile. |
| Configure | Go launcher `onboard` | Create the installation's model and API settings. |
| Start | Go launcher `start` (also the default command) | Prepare the engagement, start and check Compose services, then run the `cli` Compose service with a TTY. |
| Interactive session | `decepticon-cli` Node/Ink image | Render the TUI and call the backend. |
| Agent execution | `decepticon-quantum-agent` image in the source Compose path | Serve the API and run Quantum Agent graphs. |

The installed Go launcher is already the noninteractive CLI. The `cli`
Compose service is actually the interactive TUI. The installer can report
success after an image pull failure, leaving first-run recovery to `update`.
The TUI currently includes Docker CLI and a host Docker socket mount for
`/blue`; that gives an interactive client authority over the host daemon.

## Target distribution

1. Publish one immutable OSS version that pins the host CLI, Compose/config,
   product image, and infrastructure image set. The install and update paths
   verify that set before claiming readiness, and preserve the previous
   installation and data for rollback. Authentication setup remains a separate
   `onboard` step because the installer cannot invent model credentials.
2. Expose `decepticon` as the only required host command. Keep script
   installation for macOS, Linux/WSL and Windows; the installed CLI is a
   small Docker-aware control surface, not another backend. Preserve existing
   `start`, `attach`, and script entry points during any command naming change.
3. Keep server, TUI, and noninteractive CLI operations as distinct entry
   points. Prefer one versioned **product image** for the server and
   containerized client binaries once the TUI dependencies and privilege
   boundary allow it. Run the server as a persistent unprivileged service;
   run the TUI only on demand with a TTY. The host CLI remains a release
   asset because it must inspect Docker and start the stack before the server
   exists. A common product image does not mean a common process or user.
4. Keep sandbox execution in its own image and OpenShell boundary. Engagement
   and public-web sandboxes may use the same image while retaining separate
   instances and policies. Keep optional REA and C2 images on demand. Keep
   Postgres, Neo4j, LiteLLM and other stateful or independently operated
   services separate where their lifecycle requires it. The installer hides
   this topology behind one version and start command.
5. Remove the TUI's direct Docker socket path. `/blue` and other lifecycle
   requests go through an authenticated backend operation and the existing
   narrow infrastructure-control boundary. Do not add Docker daemon access
   to the agent server or the ordinary TUI merely to reduce image count.

Do not merge the Node/Ink runtime into the Rust server image solely to make
the release matrix shorter. Compare the current separate image with a combined
product image on amd64 and arm64 for compressed size, pull bytes, cold start,
memory, update churn, and privilege exposure. If the combined image worsens
the Docker-only first run or widens privileges, retain a separate TUI image
behind the same installer until a client port changes those measurements.

## Qualification before a distribution switch

- On clean supported hosts, run the published install command, `onboard`,
  default `decepticon` TUI, a noninteractive CLI command, and stop/restart
  against the exact versioned artifacts. Include macOS, Linux/WSL and Windows
  paths. Verify missing credentials, pull failure, interrupted install,
  upgrade, rollback, and data preservation.
- Check that every default image exists for amd64 and arm64, that each image
  has the installed version, and that no default service silently pulls
  `latest` or a separately versioned client. Test TUI input/output with a
  real PTY and the server API, not only a container build or unit test.
- Verify that ordinary TUI and server containers have no host Docker socket,
  that Blue lifecycle calls cross only the intended control boundary, and
  that separate OpenShell sandbox policies still admit the correct tools.
- Record size, pull, startup and memory measurements before retiring the
  separate `decepticon-cli` image. Keep the old Compose service name until the
  installer, launcher, docs and published release can change together.

## Migration order

First, qualify the existing installer and default start path against the
versioned Rust server. Next, move TUI lifecycle operations off the Docker
socket and establish the shared client API contract. Then build and measure a
combined product image. Finally, switch the installer, Compose and release
matrix in one candidate and verify the clean-host flow before removing the
old client image. Changes to the host CLI's implementation language are a
separate choice; users should not need to know whether that binary is Go or
Rust.
