# Beginner self-hosted workspace guide

This guide is for a first-time operator who wants to install Decepticon on a
personal computer and use it only in a local, intentionally vulnerable lab or
CTF environment that you own or are explicitly authorized to test.

The native desktop app is still in progress. This guide covers the current
self-hosted Docker distribution: the launcher, terminal CLI, and live workspace
view. It does not cover SDK/plugin development or a desktop walkthrough.

## Safety boundaries

- Use Decepticon only in an operator-owned isolated lab or CTF environment.
- Do not enter public or third-party targets into an engagement.
- Do not follow public-target scanning, exploitation, C2, phishing, or
  unrestricted autonomous-operation examples as part of this setup.
- Keep Docker and the agent sandbox on a local machine or isolated lab network.
- Red execution and specialist workloads require explicit engagement scope and
  operator approval. The setup steps below do not start an engagement.
- If you do not have an intentionally vulnerable local lab, stop after
  installation and status checks. This repository does not provide a complete
  bundled CTF by default, so the guide does not invent a lab workflow.

## What you need

### Computer requirements

Use one supported environment:

- macOS on Apple Silicon or Intel
- Linux on amd64 or arm64
- Windows 10 or 11 in PowerShell with Docker Desktop, or Windows through WSL2

Recommended resources are 16 GB RAM and at least 20 GB of free disk space.
At least 8 GB RAM and 10 GB free disk space are the stated minimums.

### Software

Install:

1. **Docker Desktop** on macOS or native Windows, or Docker Engine plus Docker
   Compose v2 on Linux or WSL2.
2. A provider credential or local model setup:
   - an API key from a supported provider,
   - a supported subscription login, or
   - Ollama running on the local host.

The Docker stack also needs an outbound HTTPS connection for provider APIs and
first-run container downloads. A provider is required for normal agent sessions,
but not for basic installer and Docker diagnostics.

### Check Docker before installing

On macOS, Linux, or WSL2, run:

```bash
docker --version
docker compose version
docker info
```

On native Windows PowerShell, run:

```powershell
docker --version
docker compose version
docker info
```

Expected result: each command prints a version or Docker daemon information.
If `docker compose version` reports a missing Compose command, update Docker
Desktop or install the Docker Compose v2 plugin.

For Ollama on WSL2 or inside Docker, use
`http://host.docker.internal:11434` from the container configuration rather than
`http://localhost:11434`. Ollama must listen on a network interface that Docker
can reach.

## 1. Install Decepticon

### macOS, Linux, or WSL2

Open a normal terminal and run:

```bash
curl -fsSL https://decepticon.red/install | bash
```

The installer downloads the launcher for your CPU, places `decepticon` on your
PATH, downloads the Compose files and example environment, and pulls the
container images. It prints a success message when these steps finish.

If the installer says `decepticon` is not found, close the terminal and open a
new one. If it still is not found, run:

```bash
echo "$PATH"
ls -l "$HOME/.local/bin/decepticon"
```

The expected user install location is `~/.local/bin/decepticon`. Add that
directory to your shell PATH if a new terminal does not find it.

### Native Windows PowerShell

Open PowerShell and run:

```powershell
irm https://decepticon.red/install.ps1 | iex
```

This installs the Windows launcher and Docker Compose configuration. Open a new
PowerShell window before the next step if the command reports that `decepticon`
is not on PATH.

## 2. Run the setup wizard

Run:

```bash
decepticon onboard
```

The wizard asks you to choose:

1. authentication method,
2. provider,
3. API key, OAuth login, or local Ollama endpoint,
4. primary model,
5. model profile, and
6. optional LangSmith tracing.

The usual first setup choice is an API-key provider plus the `eco` profile.
Choose `test` only for development or CI-style model behavior.

Expected result: configuration is saved to `~/.decepticon/.env`. A password or
API key may appear masked while it is entered; that is normal.

To discard and re-run setup:

```bash
decepticon onboard --reset
```

Do not share `~/.decepticon/.env` or paste its contents into an issue or chat.
It can contain credentials.

## 3. Start the workspace

Run:

```bash
decepticon
```

The first start can take several minutes while Docker pulls and starts images.
The launcher validates the configuration, starts the core services, waits for
health checks, and opens the terminal interface.

You should eventually see the engagement picker and interactive terminal.
Specialist services such as BloodHound and Sliver do not need to start for basic
setup and may start only when an operator requests their workloads.

## 4. Safe first checks

Inside the terminal UI, type `/` and inspect the command menu. A safe first
session does not need a target:

| Check | Command | Expected outcome |
|---|---|---|
| Help and keyboard shortcuts | `/help`, `/shortcuts` | Lists commands and keys |
| Services and model connections | `/status` | Shows session and connection status |
| Installed version | `/version` | Shows the launcher/runtime version |
| Workspace location | `/pwd` | Shows the CLI and engagement workspace paths |
| Saved conversations | `/sessions` | Lists saved conversations |

You can leave the chat without stopping services:

```text
/quit
```

Outside the terminal UI, check the service state:

```bash
decepticon status
decepticon logs
decepticon kg-health
```

`decepticon status` should show the core compose services. `decepticon logs`
shows LangGraph logs by default. `decepticon kg-health` checks the Neo4j
knowledge graph.

No scanning or attack command is needed for these checks.

## 5. Optional local-lab note

If you already have an intentionally vulnerable CTF or lab network:

1. Keep it on a private, isolated network.
2. Verify that every address is owned or explicitly authorized.
3. Configure the engagement only through the launcher and review its normalized
   scope before proceeding.
4. Keep Red execution disabled unless you intentionally select it for that
   reviewed lab scope.
5. Use Plan mode if you only want to discuss or prepare an engagement. Plan mode
   does not itself grant execution approval.

Do not type public-host addresses, scanning targets, or third-party CTF hosts
into this setup guide. The repository does not include a complete default
vulnerable target, and this guide does not provide a lab-specific exploitation
walkthrough.

## Common setup errors

### Docker is not installed or is not in PATH

Install Docker Desktop or Docker Engine, then reopen the terminal.

Verify:

```bash
docker --version
docker compose version
```

### Docker daemon is not running

Start Docker Desktop, or on Linux use the Docker service your distribution
provides. Retry `docker info`, then run `decepticon`.

The launcher diagnostic is:

```bash
decepticon doctor
```

### Docker Compose v2 is missing

Docker Compose v2 must be available as `docker compose`. A standalone
`docker-compose` command is not sufficient. Upgrade Docker Desktop or install
the Compose v2 plugin.

### Configuration or API key is missing

Run:

```bash
decepticon onboard --reset
```

Use a provider that supports the model tools Decepticon requires. Verify the
credential before restarting.

### Ollama is unreachable

If Ollama runs on the host rather than in Docker, configure it as:

```text
http://host.docker.internal:11434
```

Bind Ollama to an interface that containers can reach, for example:

```bash
OLLAMA_HOST=0.0.0.0:11434 ollama serve
```

Then run the onboard wizard again and select Ollama.

### Port conflicts

The Compose stack publishes several host ports, including LiteLLM on 4000,
LangGraph on 2024, Neo4j on 7474/7687, and PostgreSQL on 5432. Docker Desktop
port conflicts may require a local override or stopping another application that
owns the same port.

Inspect running ports before changing configuration:

```bash
docker ps
decepticon logs
```

### The stack is slow or pulls fail

The first run downloads roughly 2 GB of container images and may take longer on
a slow connection. Keep Docker running and retry:

```bash
decepticon
decepticon logs
```

### A model provider fails at runtime

Check the provider credential and model profile:

```bash
decepticon onboard
decepticon status
decepticon logs litellm
```

Do not paste OAuth tokens or API keys into chat or GitHub issues.

## Stopping and resetting

Stop every service while preserving saved data:

```bash
decepticon stop
```

Do not use destructive reset commands until you have saved data you want to
keep. A source checkout provides `make clean`, but that removes volumes and
reset state. For a normal installed copy, prefer `decepticon stop` first.

To remove the complete installation, use:

```bash
decepticon remove
```

For local backup and removal behavior, read the launcher confirmation carefully
before proceeding.

## Quick command reference

| Task | Command |
|---|---|
| Configure credentials | `decepticon onboard` |
| Reset setup | `decepticon onboard --reset` |
| Start | `decepticon` |
| Check Docker and setup | `decepticon doctor` |
| Check running services | `decepticon status` |
| Follow logs | `decepticon logs` |
| Follow LiteLLM logs | `decepticon logs litellm` |
| Check knowledge graph | `decepticon kg-health` |
| Stop services | `decepticon stop` |
| Update | `decepticon update` |
| Remove installation | `decepticon remove` |

For more detail, continue with:

- [Getting started](getting-started.md)
- [Complete setup guide](setup-guide.md)
- [CLI reference](cli-reference.md)
- [Engagement workflow](engagement-workflow.md)
- [RoE provisioning](roe-provisioning.md)
