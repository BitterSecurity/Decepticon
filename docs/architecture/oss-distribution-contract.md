# OSS distribution and client boundary

Status: the new-install distribution path shipped in v3.0.0; existing-data
migration and full parity remain open. The completion gates remain in [GOAL.md](GOAL.md) and
[the migration design](rust-quantum-migration-design.md).

## User contract

An OSS user installs Decepticon with Docker and Docker Compose already
available. One versioned installation provides a host `decepticon` executable,
the matching configuration, and the images required for the default path.
`decepticon onboard` collects the model credentials. Running `decepticon`
starts the backend when needed and opens the interactive TUI. The same
executable accepts noninteractive subcommands with machine-readable results.
With no terminal, the default command reports how to use a noninteractive
subcommand instead of waiting for TUI input. The user does not select or
install individual runtime images.

The host executable is the **CLI**: it owns installation updates, onboarding,
start/stop, status, diagnostics, and automation-friendly commands. Its default
interactive mode is the **TUI**. The **agent server** owns execution and
persisted state. These are code and process roles, not three user installs or
three product versions. Both CLI and TUI operations use the same authorized
server API and Engagement identity; neither runs a second agent runtime.

## Published v3.0.0 path

| Step | Current artifact | User-visible action |
|---|---|---|
| Install | `scripts/install.sh` or `scripts/install.ps1` | Download the release-pinned Compose/config files and verified Go launcher; pull Compose images with the `cli` profile. |
| Configure | Go launcher `onboard` | Create the installation's model and API settings. |
| Start | Go launcher `start` (also the default command) | Prepare the engagement, start and check Compose services, then run the `cli` Compose service with a TTY. |
| Interactive session | `decepticon-cli` Node/Ink image | Render the TUI and call the backend. |
| Agent execution | Published `decepticon-quantum-agent:3.0.0` image | Serve the API and run Quantum Agent graphs. |

The installed Go launcher is already the noninteractive CLI. The `cli`
Compose service is actually the interactive TUI. The installer can report
success after an image pull failure, leaving first-run recovery to `update`.
The TUI currently includes Docker CLI and a host Docker socket mount for
`/blue`; that gives an interactive client authority over the host daemon.
For releases with Sigstore bundles, both installers use a host `cosign` when
available and otherwise run a digest-pinned upstream cosign image with only
the public blob and bundle mounted read-only. The verifier needs access to
Sigstore's trust root service. The image is an installation tool, not a
Decepticon service or an additional product image release.

## Target distribution

1. Publish one immutable OSS version that pins the host executable,
   Compose/config, server image, and infrastructure image set. The install and
   update paths verify that set before claiming readiness, and preserve the
   previous installation and data for rollback. Authentication setup remains a separate
   `onboard` step because the installer cannot invent model credentials. The
   installer must perform release-signature verification without requiring a
   separately installed language runtime or verifier on the host.
2. Expose `decepticon` as the only required host command. Keep script
   installation for macOS, Linux/WSL and Windows. The installed executable
   offers noninteractive subcommands and renders the TUI on an interactive
   terminal. Its Docker-aware lifecycle module starts the backend; its client
   modules use the backend API. Preserve existing `start`, `attach`, and
   script entry points during any command naming change.
3. Ship the CLI and TUI in that **one host executable**. The agent server is
   a version-matched, persistent unprivileged Docker service; it is not
   embedded in the host CLI. Sandbox tools and other infrastructure run in
   their own containers. During migration, the Go host CLI may continue to
   launch the Node/Ink TUI container behind the same command. Retire that
   separate TUI image only after a native host TUI reaches interaction and
   API parity on all supported operating systems.
4. Keep sandbox execution in its own image and OpenShell boundary. Engagement
   and public-web sandboxes may use the same image while retaining separate
   instances and policies. Keep optional REA and C2 images on demand. Keep
   Postgres, Neo4j, LiteLLM and other stateful or independently operated
   services separate where their lifecycle requires it. The installer hides
   this topology behind one version and start command.
5. Remove the containerized TUI's host Docker socket mount. `/blue` and
   other in-session lifecycle requests go through an authenticated backend
   operation and the narrow infrastructure-control boundary. The host CLI's
   explicit install/start/stop operations may use the local Docker client;
   TUI rendering and agent requests do not receive direct daemon access.

Do not merge the Node/Ink runtime into the Rust server image to make the
release matrix shorter. Compare a native host TUI implementation with the
current Ink client using real PTY interaction, event parity, installer size,
first-run time, and cross-platform behavior. The native client may use Rust or
another suitable implementation, but its language must not create a second
host installation or change the server's execution ownership.

## Qualification before a distribution switch

- On clean supported hosts, run the published install command, `onboard`,
  default `decepticon` TUI, a noninteractive CLI command, and stop/restart
  against the exact versioned artifacts. Include macOS, Linux/WSL and Windows
  paths. Verify missing credentials, pull failure, interrupted install,
  upgrade, rollback, and data preservation. Verify the signed-release path on
  a host with Docker and platform-native shell tools but no preinstalled
  `cosign`, Node, Python, Go, or Rust.
- Check that every default image exists for amd64 and arm64, that each image
  has the installed version, and that no default service silently pulls
  `latest`. Test the host TUI with a real PTY and the server API, and test
  noninteractive output, exit codes, and no-terminal behavior through the same
  executable.
- Verify that the server and any transition TUI container have no host Docker
  socket, that Blue lifecycle calls cross only the intended control boundary,
  and that separate OpenShell sandbox policies still admit the correct tools.
- Record host binary size, download, first-run and memory measurements before
  retiring the separate `decepticon-cli` image. Keep the old Compose service
  name until the installer, launcher, docs and published release can change
  together.

## Migration order

First, qualify the existing installer and default start path against the
versioned Rust server. Next, move TUI lifecycle operations off the Docker
socket and establish the shared client API contract. Then implement and
measure native host TUI mode within the `decepticon` executable. Finally,
switch the installer, Compose and release matrix in one candidate and verify
the clean-host flow before removing the old client image. A Go-to-Rust CLI
rewrite is a separate choice; users should not need to know its language.
