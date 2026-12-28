#!/usr/bin/env python3
"""Check every bind and named volume in the v2 default Compose render."""

import json
import os
import pathlib
import subprocess
import sys

SERVICES = {"langgraph", "litellm", "neo4j", "postgres", "sandbox", "skillogy"}
VOLUMES = {"langgraph_data", "postgres_data", "neo4j_data", "neo4j_logs"}


def fail(reason: str) -> None:
    raise SystemExit(f"unsafe v2 Compose mount: {reason}")


def main() -> None:
    if len(sys.argv) != 4:
        fail("expected installed home, bound home and project")
    installed = pathlib.Path(sys.argv[1]).resolve(strict=True)
    bound = pathlib.Path(sys.argv[2])
    project = sys.argv[3]
    command = [
        "docker",
        "compose",
        "--env-file",
        str(installed / ".env"),
        "-f",
        str(installed / "docker-compose.yml"),
        "-p",
        project,
        "config",
        "--format",
        "json",
    ]
    environment = {
        key: os.environ[key]
        for key in (
            "PATH",
            "HOME",
            "DOCKER_HOST",
            "DOCKER_CONTEXT",
            "DOCKER_CONFIG",
            "XDG_RUNTIME_DIR",
        )
        if key in os.environ
    }
    try:
        rendered = json.loads(
            subprocess.check_output(command, text=True, cwd=installed, env=environment)
        )
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        fail(f"cannot render configuration: {exc}")
    if set(rendered.get("services", {})) != SERVICES:
        fail("the installation is not the six-service default profile")
    seen_volumes: set[str] = set()
    for name, service in rendered["services"].items():
        for mount in service.get("volumes", []):
            if not isinstance(mount, dict):
                fail(f"unreadable mount in {name}")
            kind, source = mount.get("type"), mount.get("source")
            if kind == "volume":
                if source not in VOLUMES:
                    fail(f"unexpected volume in {name}: {source}")
                seen_volumes.add(source)
            elif kind == "bind":
                if source == "/dev/null":
                    continue
                if not isinstance(source, str):
                    fail(f"unreadable bind source in {name}")
                try:
                    relative = pathlib.Path(source).relative_to(bound)
                except ValueError:
                    try:
                        relative = pathlib.Path(source).relative_to(installed)
                    except ValueError:
                        fail(f"bind source outside restored home in {name}: {source}")
                actual = installed / relative
                if actual.is_symlink() or not actual.resolve().is_relative_to(installed):
                    fail(f"bind source linked outside home in {name}: {source}")
            else:
                fail(f"unsupported mount type in {name}: {kind}")
    if seen_volumes != VOLUMES:
        fail("the default state volumes are incomplete")
    print("verified default v2 Compose mounts are within the archived home and four volumes")


if __name__ == "__main__":
    main()
