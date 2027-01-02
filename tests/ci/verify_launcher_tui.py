"""Run the source-built Go launcher through an installed-layout TUI smoke.

The home and credentials are disposable fixtures. This does not download a
public installer, invoke a model, or authorize an engagement scope.
"""

from __future__ import annotations

import argparse
import fcntl
import json
import os
import pty
import select
import shutil
import signal
import struct
import subprocess
import sys
import termios
import time
from pathlib import Path

from verify_tui_image import plain_output, visible_tail

ENGAGEMENT = "ci-session"
FIXTURE_MODEL_KEY = "eyJ-shaped-or-not-just-long-enough"
STACK_NAME = "launcher-ci"


def stage_home(source: Path, home: Path) -> str:
    """Copy installed inputs without touching an existing home."""
    if not home.name.startswith("launcher-smoke-"):
        raise ValueError("launcher smoke home needs a launcher-smoke-* basename")
    fixture = source.joinpath(".env").read_text(encoding="utf-8")
    if "LITELLM_MASTER_KEY=ci-fixture-master-key" not in fixture.splitlines():
        raise ValueError("launcher smoke requires the Blue CI fixture environment")
    home.mkdir(mode=0o700, exist_ok=True)
    if any(home.iterdir()):
        raise ValueError("launcher smoke home must be empty")
    version = source.joinpath("VERSION").read_text(encoding="utf-8").strip() + "-dev"
    if not version or "/" in version or " " in version:
        raise ValueError("invalid development version")
    shutil.copy2(source / "docker-compose.yml", home / "docker-compose.yml")
    shutil.copy2(source / ".env.example", home / ".env.example")
    (home / "config").mkdir()
    shutil.copy2(source / "config/litellm.yaml", home / "config/litellm.yaml")
    # Public installers do not ship either path. Compose creates an empty
    # postgres-init bind directory, while the launcher writes the gateway
    # TOML and overrides OPENSHELL_GATEWAY_TOML before starting Compose.
    for unshipped in (
        "containers/postgres-init",
        "containers/openshell/gateway.docker.toml",
        "openshell-gateway.toml",
    ):
        if (home / unshipped).exists():
            raise AssertionError(f"synthetic install unexpectedly shipped {unshipped}")
    owner = f"{os.getuid()}:{os.getgid()}"
    if os.getuid() == 0 or os.getgid() == 0:
        raise ValueError("launcher smoke must run as a regular host user")
    additions = {
        "AUTO_UPDATE": "false",
        "DECEPTICON_AUTH_PRIORITY": "minimax_api",
        "DECEPTICON_HOME": str(home),
        "DECEPTICON_LITELLM_USER": owner,
        "DECEPTICON_MODEL_PROFILE": "test",
        "DECEPTICON_MOUSE": "0",
        "DECEPTICON_RUNTIME_USER": owner,
        "DECEPTICON_STACK_NAME": STACK_NAME,
        "DECEPTICON_STARTUP_TIMEOUT_SECONDS": "720",
        "DECEPTICON_TELEMETRY": "off",
        "MINIMAX_API_KEY": FIXTURE_MODEL_KEY,
    }
    with (home / ".env").open("w", encoding="utf-8") as output:
        output.write(fixture.rstrip("\n") + "\n")
        for key, value in additions.items():
            output.write(f"{key}={value}\n")
    (home / ".env").chmod(0o600)
    (home / ".version").write_text(version + "\n", encoding="utf-8")
    (home / ".starred").touch()
    (home / "workspace" / ENGAGEMENT).mkdir(parents=True)
    (home / "host-home").mkdir()
    return version


def tag_built_images(source: Path, version: str) -> None:
    """Give locally built Compose images the synthetic installed version."""
    rendered = subprocess.check_output(
        ["docker", "compose", "--profile", "cli", "config", "--format", "json"],
        cwd=source,
        text=True,
        timeout=30,
    )
    services = json.loads(rendered)["services"]
    selected = {
        name: service
        for name, service in services.items()
        if not service.get("profiles") or "cli" in service["profiles"]
    }
    required_services = (
        "cli",
        "langgraph",
        "litellm",
        "skillogy",
        "openshell-gateway",
        "openshell-sandbox-image",
    )
    for required in required_services:
        if required not in selected or not selected[required].get("build"):
            raise AssertionError(f"installed profile lacks a local build for {required}")
    required_images = {selected[name]["image"] for name in required_services}
    tagged: set[str] = set()
    for service in selected.values():
        if not service.get("build"):
            continue
        image = service.get("image", "")
        if not image.startswith("ghcr.io/bittersecurity/decepticon-") or not image.endswith(
            ":latest"
        ):
            raise AssertionError(f"unexpected locally built image: {image}")
        if image in tagged:
            continue
        target = image.removesuffix(":latest") + ":" + version
        original_id = subprocess.check_output(
            ["docker", "image", "inspect", "--format", "{{.Id}}", image],
            text=True,
            timeout=15,
        ).strip()
        subprocess.run(["docker", "tag", image, target], check=True, timeout=15)
        installed_id = subprocess.check_output(
            ["docker", "image", "inspect", "--format", "{{.Id}}", target],
            text=True,
            timeout=15,
        ).strip()
        if installed_id != original_id:
            raise AssertionError(f"local image id changed while tagging {image}")
        tagged.add(image)
    if not required_images <= tagged:
        raise AssertionError("an installed-profile image was not built locally")
    print(f"Tagged {len(tagged)} exact local product images for {version}")


def drive_launcher(launcher: Path, home: Path, timeout: float) -> None:
    """Select an empty-scope fixture and use /status in the real TUI."""
    env = os.environ.copy()
    env.update(
        HOME=str(home / "host-home"),
        DECEPTICON_HOME=str(home),
        DECEPTICON_OPSCONTROL_RUN_DIR=str(home / "run"),
        DECEPTICON_MOUSE="0",
        DECEPTICON_STACK_NAME=STACK_NAME,
        DECEPTICON_TELEMETRY="off",
        TERM="xterm-256color",
    )
    # The launcher sets these from the chosen engagement. The previous direct
    # Compose smoke may have exported another workspace in this CI job.
    for key in (
        "DECEPTICON_ENGAGEMENT_WORKSPACE",
        "DECEPTICON_RUNTIME_ENGAGEMENT",
        "DECEPTICON_TRUSTED_STATE_ROOT",
        "DECEPTICON_COMPOSE_PROJECT",
    ):
        env.pop(key, None)
    command = [str(launcher), "--no-update", "--no-mouse"]
    pid, master = pty.fork()
    if pid == 0:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 35, 120, 0, 0))
        os.execvpe(command[0], command, env)

    output = bytearray()
    status: int | None = None
    deadline = time.monotonic() + timeout

    def reap() -> int | None:
        nonlocal status
        if status is None:
            child, result = os.waitpid(pid, os.WNOHANG)
            if child:
                status = result
        return status

    def collect_until(
        markers: tuple[bytes, ...], since: int = 0, stage_timeout: float | None = None
    ) -> None:
        stage_deadline = deadline
        if stage_timeout is not None:
            stage_deadline = min(deadline, time.monotonic() + stage_timeout)
        while time.monotonic() < stage_deadline:
            visible = plain_output(bytes(output[since:]))
            if all(marker in visible for marker in markers):
                return
            ready, _, _ = select.select([master], [], [], 0.2)
            if ready:
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    chunk = b""
                if chunk:
                    output.extend(chunk)
                    if len(output) > 4_000_000:
                        raise AssertionError("launcher emitted more than 4 MB of terminal output")
                elif reap() is not None:
                    break
            elif reap() is not None:
                break
        names = [marker.decode("utf-8", errors="replace") for marker in markers]
        raise AssertionError(f"launcher did not render {names} before exit or timeout")

    try:
        # A new installed home prompts for one-time telemetry consent even if
        # its .env already says "off". Exercise the real No path rather than
        # injecting a migration receipt or skipping the first-run UI.
        collect_until((b"Share basic telemetry", b"No, keep it off"), stage_timeout=45)
        start = len(output)
        os.write(master, b"n")
        collect_until((b"Telemetry: kept off.",), since=start, stage_timeout=45)
        collect_until((b"engagements (1)", ENGAGEMENT.encode()), stage_timeout=90)
        # The first picker row is New; the only saved row is our unapproved
        # fixture. Split Down and Return so Bubble Tea handles two key events.
        os.write(master, b"\x1b[B")
        time.sleep(0.4)
        os.write(master, b"\r")
        collect_until((b"[5/5] Connect", b"Conversation"))
        start = len(output)
        os.write(master, b"/status")
        collect_until((b"/status",), since=start)
        start = len(output)
        os.write(master, b"\r")
        collect_until((f"Engagement: {ENGAGEMENT}".encode(), b"LangGraph: connected"), since=start)
        os.write(master, b"\x03")
        while time.monotonic() < deadline and reap() is None:
            ready, _, _ = select.select([master], [], [], 0.2)
            if ready:
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    chunk = b""
                output.extend(chunk)
                if len(output) > 4_000_000:
                    raise AssertionError("launcher emitted more than 4 MB of terminal output")
        if reap() is None:
            raise AssertionError("launcher did not exit after idle TUI Ctrl+C")
        exit_code = os.waitstatus_to_exitcode(status)
        if exit_code != 0:
            raise AssertionError(f"launcher exited {exit_code}, expected 0")
        print("Go launcher selected a fixture, opened connected TUI, and exited (0)")
    except Exception:
        print(visible_tail(output), file=sys.stderr)
        raise
    finally:
        if reap() is None:
            try:
                os.killpg(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            for _ in range(10):
                if reap() is not None:
                    break
                time.sleep(0.1)
            if reap() is None:
                os.killpg(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
        os.close(master)


def verify_installed_bind_sources(home: Path) -> None:
    """Check bind inputs after the launcher has prepared the installed home."""
    gateway = home / "openshell-gateway.toml"
    init_dir = home / "containers/postgres-init"
    if not gateway.is_file() or gateway.is_symlink():
        raise AssertionError("launcher did not render an installed gateway TOML file")
    if not init_dir.is_dir() or init_dir.is_symlink() or any(init_dir.iterdir()):
        raise AssertionError(
            "installed postgres-init bind must be an empty Compose-created directory"
        )

    env = os.environ.copy()
    for key in (
        "DECEPTICON_ENGAGEMENT_WORKSPACE",
        "DECEPTICON_RUNTIME_ENGAGEMENT",
        "DECEPTICON_TRUSTED_STATE_ROOT",
        "DECEPTICON_COMPOSE_PROJECT",
    ):
        env.pop(key, None)
    env.update(
        DECEPTICON_ENGAGEMENT_WORKSPACE=str(home / "workspace" / ENGAGEMENT),
        DECEPTICON_HOME=str(home),
        DECEPTICON_RUNTIME_ENGAGEMENT=ENGAGEMENT,
        DECEPTICON_STACK_NAME=STACK_NAME,
        DECEPTICON_TRUSTED_STATE_ROOT=str(home / "trusted"),
        OPENSHELL_GATEWAY_TOML=str(gateway),
    )
    rendered = subprocess.check_output(
        ["docker", "compose", "--profile", "cli", "config", "--format", "json"],
        cwd=home,
        env=env,
        text=True,
        timeout=30,
    )
    services = json.loads(rendered)["services"]
    for service_name, service in services.items():
        for mount in service.get("volumes", []):
            if mount.get("type") != "bind":
                continue
            source = Path(mount["source"])
            if source.is_relative_to(home) and not source.exists():
                raise AssertionError(f"installed {service_name} bind source is missing: {source}")

    def bind_source(service: str, target: str) -> Path:
        matches = [
            mount
            for mount in services[service].get("volumes", [])
            if mount.get("type") == "bind" and mount.get("target") == target
        ]
        if len(matches) != 1:
            raise AssertionError(f"{service} must have one bind source for {target}")
        source = Path(matches[0]["source"])
        if not source.exists():
            raise AssertionError(f"{service} bind source is missing: {source}")
        return source

    if bind_source("postgres", "/docker-entrypoint-initdb.d") != init_dir:
        raise AssertionError("installed Postgres bind points outside the synthetic home")
    if bind_source("openshell-gateway", "/etc/openshell/gateway.toml") != gateway:
        raise AssertionError("expected Compose gateway bind does not use the generated TOML")

    # The config above is rendered with the launcher's documented variables;
    # only container inspection proves what the Go child actually started.
    project = "decepticon-" + STACK_NAME
    for service, target, expected in (
        ("postgres", "/docker-entrypoint-initdb.d", init_dir),
        ("openshell-gateway", "/etc/openshell/gateway.toml", gateway),
    ):
        ids = subprocess.check_output(
            [
                "docker",
                "ps",
                "--filter",
                f"label=com.docker.compose.project={project}",
                "--filter",
                f"label=com.docker.compose.service={service}",
                "--format",
                "{{.ID}}",
            ],
            text=True,
            timeout=15,
        ).splitlines()
        if len(ids) != 1:
            raise AssertionError(f"expected one running {project} {service}, found {len(ids)}")
        mounts = json.loads(
            subprocess.check_output(
                ["docker", "inspect", "--format", "{{json .Mounts}}", ids[0]],
                text=True,
                timeout=15,
            )
        )
        actual = [mount for mount in mounts if mount["Destination"] == target]
        if len(actual) != 1 or actual[0]["Type"] != "bind" or actual[0]["Source"] != str(expected):
            raise AssertionError(f"running {service} has an unexpected {target} bind source")
    print("Running launcher stack uses the generated gateway and empty Postgres init bind")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--home", required=True, type=Path)
    parser.add_argument("--launcher", required=True, type=Path)
    parser.add_argument("--timeout", type=float, default=900.0)
    args = parser.parse_args()
    source = Path(__file__).resolve().parents[2]
    home = args.home.resolve()
    runner_temp = Path(os.environ.get("RUNNER_TEMP", "/nonexistent")).resolve()
    if os.environ.get("GITHUB_ACTIONS") != "true" or home.parent != runner_temp:
        raise ValueError("live launcher smoke requires a child of the CI runner temp directory")
    if not args.launcher.is_file():
        raise ValueError("source-built launcher is missing")
    version = stage_home(source, home)
    tag_built_images(source, version)
    drive_launcher(args.launcher.resolve(), home, args.timeout)
    verify_installed_bind_sources(home)


if __name__ == "__main__":
    main()
