"""A1 system map stays aligned with shipped entry points.

The map is documentation. These checks fail when a listed source surface
gains an entry that the map omits, or when the map cites a path that the
tree no longer contains.
"""

from __future__ import annotations

import json
import re
from pathlib import Path


def _repo_root() -> Path:
    here = Path(__file__).resolve()
    for parent in here.parents:
        if (parent / "GOAL.md").is_file() and (parent / "docs").is_dir():
            return parent
    raise RuntimeError("repository root not found")


ROOT = _repo_root()
MAP = ROOT / "docs" / "architecture" / "system-map.md"


def _map_text() -> str:
    return MAP.read_text(encoding="utf-8")


def _compose_services(path: Path) -> set[str]:
    names: set[str] = set()
    in_services = False
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("services:"):
            in_services = True
            continue
        if in_services and line and not line.startswith(" ") and not line.startswith("#"):
            break
        match = re.match(r"^  ([A-Za-z0-9_-]+):$", line)
        if in_services and match:
            names.add(match.group(1))
    return names


def test_map_exists_and_is_linked_from_existing_maps() -> None:
    text = _map_text()
    assert "A1 system map" in text
    for relative in (
        "GOAL.md",
        "docs/architecture/rust-quantum-migration-design.md",
        "docs/architecture/rust-migration-roadmap.md",
        "docs/design/rust-port-obligations.md",
        "docs/verification/product-runtime-baseline.md",
        "docs/agent-file-mapping.md",
    ):
        linked = (ROOT / relative).read_text(encoding="utf-8")
        assert "system-map.md" in linked, relative


def test_map_lists_compose_graphs_and_stage0_services() -> None:
    text = _map_text()
    services = _compose_services(ROOT / "docker-compose.yml")
    services |= _compose_services(ROOT / "docker-compose.quantum.yml")
    services |= _compose_services(ROOT / "docker-compose.havoc.yml")
    missing = sorted(name for name in services if name not in text)
    assert missing == []

    graphs = json.loads((ROOT / "langgraph.json").read_text(encoding="utf-8"))["graphs"]
    missing_graphs = sorted(name for name in graphs if f"`{name}`" not in text)
    assert missing_graphs == []

    registry = (ROOT / "packages/decepticon/decepticon/graph_registry.py").read_text(
        encoding="utf-8"
    )
    plugin_block = registry.split("PLUGIN_GRAPHS", 1)[1].split("# Mapping from bundle name", 1)[0]
    plugin_graphs = re.findall(r'"([a-z_]+)":', plugin_block)
    missing_plugins = sorted(name for name in plugin_graphs if f"`{name}`" not in text)
    assert missing_plugins == []

    implementation = json.loads(
        (ROOT / "benchmark/product_runtime/implementations/python-langgraph.v1.json").read_text(
            encoding="utf-8"
        )
    )
    missing_required = sorted(
        name for name in implementation["required_services"] if name not in text
    )
    assert missing_required == []


def test_map_lists_launcher_mcp_cli_and_quantum_bins() -> None:
    text = _map_text()
    launcher_uses = []
    for path in (ROOT / "clients/launcher/cmd").rglob("*.go"):
        if path.name.endswith("_test.go"):
            continue
        launcher_uses.extend(re.findall(r'Use:\s+"([^"]+)"', path.read_text(encoding="utf-8")))
    commands = set()
    for use in launcher_uses:
        token = use.split()[0]
        if token != "decepticon":
            commands.add(token)
    missing_commands = sorted(name for name in commands if name not in text)
    assert missing_commands == []

    mcp_tools = []
    mcp_dir = ROOT / "packages/decepticon/decepticon/mcp_server"
    for path in mcp_dir.glob("tools_*.py"):
        mcp_tools.extend(
            re.findall(
                r"async def (decepticon_[a-z_]+)\(",
                path.read_text(encoding="utf-8"),
            )
        )
    missing_tools = sorted(name for name in mcp_tools if name not in text)
    assert missing_tools == []

    cli_main = (ROOT / "packages/decepticon/decepticon/cli/__main__.py").read_text(encoding="utf-8")
    subcommands = re.findall(r'if sub == "([^"]+)"', cli_main)
    missing_cli = sorted(name for name in subcommands if name not in text)
    assert missing_cli == []

    bins = []
    bin_root = ROOT / "runtime/quantum-agent/src/bin"
    for path in bin_root.iterdir():
        bins.append(path.stem if path.is_file() else path.name)
    missing_bins = sorted(name for name in bins if name not in text)
    assert missing_bins == []


def test_map_records_preservation_and_does_not_claim_later_stages() -> None:
    text = _map_text()
    for needle in (
        "langgraph_data",
        "postgres_data",
        "neo4j_data",
        "quantum_postgres_data",
        "index.sqlite",
        "plan/roe.json",
        "events.jsonl",
        "migration_supported=false",
        "does not start A2 or later stages",
    ):
        assert needle in text
    changelog = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    assert "A1 system map" not in changelog
