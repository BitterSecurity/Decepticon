"""Check development metadata against VERSION, or refresh it with --write.

Only local development versions are eligible. No network or dependency resolution.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FINAL = r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}"
PACKAGES = ("decepticon", "decepticon-core", "decepticon-sdk")


def _replace(text: str, pattern: str, version: str, path: Path) -> str:
    updated, count = re.subn(pattern, lambda match: match[1] + version, text, flags=re.M)
    if count != 1:
        raise ValueError(f"{path}: expected one development version, found {count}")
    return updated


def changes(root: Path) -> dict[Path, str]:
    base = (root / "VERSION").read_text(encoding="utf-8").strip()
    if not re.fullmatch(FINAL, base):
        raise ValueError("VERSION must contain a final X.Y.Z version")
    dev, python = base + "-dev", base + ".dev0"
    pending: dict[Path, str] = {}

    def update(path: Path, pattern: str, version: str) -> str:
        if path.is_symlink():
            raise ValueError(f"{path}: refusing to update a symbolic link")
        previous = path.read_bytes().decode("utf-8")
        updated = _replace(pending.get(path, previous), pattern, version, path)
        if updated != previous:
            pending[path] = updated
        return updated

    lock = root / "uv.lock"
    for name in (*PACKAGES, "decepticon-workspace"):
        workspace = name == "decepticon-workspace"
        directory = root if workspace else root / "packages" / name
        path = directory / "pyproject.toml"
        text = update(path, rf'^(version = "){FINAL}\.dev0(?="$)', python)
        project = tomllib.loads(text)["project"]
        if project["name"] != name or project["version"] != python:
            raise ValueError(f"{path}: unexpected project metadata")
        source = 'virtual = "."' if workspace else f'editable = "packages/{name}"'
        pattern = (
            rf'^(name = "{re.escape(name)}"\nversion = "){FINAL}\.dev0'
            rf'(?="\nsource = \{{ {re.escape(source)} \}}$)'
        )
        update(lock, pattern, python)
        if not workspace:
            module = directory / name.replace("-", "_") / "__init__.py"
            update(module, rf'^(_DEV_VERSION = "){FINAL}-dev(?=")', dev)

    tomllib.loads(pending.get(lock, lock.read_text(encoding="utf-8")))

    telemetry = root / "packages/decepticon/decepticon/telemetry/config.py"
    update(telemetry, rf'^(DEV_VERSION = "){FINAL}-dev(?=")', dev)
    for path, prefix in (
        (root / "clients/tui/package.json", r"^  "),
        (
            root / "package-lock.json",
            r'^    "clients/tui": \{\n      "name": "@decepticon/tui",\n      ',
        ),
    ):
        text = update(path, rf'({prefix}"version": "){FINAL}-dev(?=")', dev)
        data = json.loads(text)
        metadata = data if path.name == "package.json" else data["packages"]["clients/tui"]
        if metadata["name"] != "@decepticon/tui" or metadata["version"] != dev:
            raise ValueError(f"{path}: unexpected TUI metadata")

    rust = root / "runtime/quantum-agent"
    cargo = rust / "Cargo.toml"
    cargo_lock = rust / "Cargo.lock"
    manifest = update(cargo, rf'^(version = "){FINAL}-dev(?="$)', dev)
    if tomllib.loads(manifest)["package"]["version"] != dev:
        raise ValueError(f"{cargo}: unexpected Rust package version")
    locked = update(
        cargo_lock,
        rf'^(name = "decepticon-quantum-runtime"\nversion = "){FINAL}-dev(?="$)',
        dev,
    )
    packages = [
        package
        for package in tomllib.loads(locked)["package"]
        if package["name"] == "decepticon-quantum-runtime"
    ]
    if len(packages) != 1 or packages[0]["version"] != dev:
        raise ValueError(f"{cargo_lock}: unexpected Rust lock version")

    inventory = rust / "assets/work_graph_inventory.json"
    recorded = {
        entry["path"]: entry["sha256"]
        for entry in json.loads(inventory.read_text(encoding="utf-8"))["groups"]["quantum_api"]
    }
    for path in (cargo, cargo_lock):
        old_hash = hashlib.sha256(path.read_bytes()).hexdigest()
        if recorded.get(path.name) != old_hash:
            raise ValueError(f"{inventory}: stale digest for {path.name}")
        new_hash = hashlib.sha256(
            pending.get(path, path.read_text(encoding="utf-8")).encode()
        ).hexdigest()
        update(inventory, rf'(\{{"path":"{path.name}","sha256":")[0-9a-f]{{64}}(?="\}})', new_hash)
    json.loads(pending.get(inventory, inventory.read_text(encoding="utf-8")))

    update(
        rust / "src/telemetry/config.rs",
        rf'^(pub const DEV_VERSION: &str = "){FINAL}-dev(?=";)',
        dev,
    )
    update(
        rust / "src/telemetry/tests.rs",
        rf'(resolve_config\(&env\(&\[\("DECEPTICON_VERSION", raw\)\]\)\)\.version,\n\s+"){FINAL}-dev(?=")',
        dev,
    )
    cli = root / "containers/cli.Dockerfile"
    quantum = root / "containers/quantum-agent.Dockerfile"
    update(cli, rf"^(ARG VERSION=){FINAL}-dev(?=$)", dev)
    update(quantum, rf"^(ARG VERSION=){FINAL}-dev(?=$)", dev)
    update(
        quantum,
        rf"^(# Release builds pass VERSION=<tag>; unstamped local builds report ){FINAL}-dev(?=$)",
        dev,
    )
    update(
        root / "docker-compose.yml", rf"^(        VERSION: \$\{{VERSION:-){FINAL}-dev(?=\}}$)", dev
    )
    return pending


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true", help="apply the listed metadata changes")
    args = parser.parse_args()
    try:
        pending = changes(ROOT)
    except (OSError, ValueError, KeyError, TypeError) as exc:
        print(f"error: cannot check development metadata: {exc}", file=sys.stderr)
        return 2
    for path, text in pending.items():
        print(path.relative_to(ROOT))
        if args.write:
            path.write_bytes(text.encode("utf-8"))
    return int(bool(pending) and not args.write)


if __name__ == "__main__":
    raise SystemExit(main())
