"""A2 runtime contract stays aligned with current client callers.

The contract is documentation. These checks fail when a listed product
caller gains an HTTP path, SDK method, operator route, stream mode, or
Work route that the contract omits.
"""

from __future__ import annotations

import re
from pathlib import Path


def _repo_root() -> Path:
    here = Path(__file__).resolve()
    for parent in here.parents:
        if (parent / "docs/architecture/GOAL.md").is_file():
            return parent
    raise RuntimeError("repository root not found")


ROOT = _repo_root()
CONTRACT = ROOT / "docs" / "architecture" / "runtime-contract.md"

_SKIP_NAME_MARKERS = (".test.", "_test.")
_PRODUCT_SUFFIXES = {".go", ".ts", ".tsx", ".js", ".py", ".rs"}


def _contract_text() -> str:
    return CONTRACT.read_text(encoding="utf-8")


def _is_product_source(path: Path) -> bool:
    if path.suffix not in _PRODUCT_SUFFIXES:
        return False
    name = path.name
    if any(marker in name for marker in _SKIP_NAME_MARKERS):
        return False
    if "tests" in path.parts or name.startswith("test_"):
        return False
    return True


def _iter_product_files(*relatives: str) -> list[Path]:
    files: list[Path] = []
    for relative in relatives:
        root = ROOT / relative
        if root.is_file():
            files.append(root)
            continue
        files.extend(
            path for path in root.rglob("*") if path.is_file() and _is_product_source(path)
        )
    return files


def test_contract_exists_and_is_linked_from_existing_maps() -> None:
    text = _contract_text()
    assert "A2 runtime contract" in text
    for relative in (
        "docs/architecture/GOAL.md",
        "docs/architecture/rust-quantum-migration-design.md",
        "docs/architecture/system-map.md",
        "docs/architecture/rust-migration-roadmap.md",
        "docs/design/engagement-session-contract.md",
        "docs/design/rust-port-obligations.md",
        "docs/verification/product-runtime-baseline.md",
    ):
        linked = (ROOT / relative).read_text(encoding="utf-8")
        assert "runtime-contract.md" in linked, relative


def test_contract_lists_langgraph_http_paths_used_by_clients() -> None:
    text = _contract_text()
    required = {
        "GET /ok",
        "POST /assistants/search",
        "POST /threads",
        "POST /threads/search",
        "GET /threads/{id}",
        "PATCH /threads/{id}",
        "GET /threads/{id}/state",
        "POST /threads/{id}/runs",
        "GET /threads/{id}/runs",
        "GET /threads/{id}/runs/{run_id}",
        "POST /threads/{id}/runs/stream",
        "GET /threads/{id}/runs/{run_id}/stream",
        "POST /threads/{id}/runs/{run_id}/cancel",
        "POST /runs/stream",
        "POST /runs/wait",
    }
    missing = sorted(item for item in required if item not in text)
    assert missing == []

    launcher_needles = {
        "/ok": "GET /ok",
        "/assistants/search": "POST /assistants/search",
        "/threads/search": "POST /threads/search",
        "/threads/%s/state": "GET /threads/{id}/state",
        "/threads/%s/runs?limit=": "GET /threads/{id}/runs",
        "/threads/%s/runs/%s/cancel": "POST /threads/{id}/runs/{run_id}/cancel",
    }
    launcher_text = "\n".join(
        path.read_text(encoding="utf-8") for path in _iter_product_files("clients/launcher")
    )
    missing_launcher = sorted(
        source
        for source, recorded in launcher_needles.items()
        if source in launcher_text and recorded not in text
    )
    assert missing_launcher == []

    tui_needles = {
        "/ok": "GET /ok",
        "/assistants/search": "POST /assistants/search",
        "/_decepticon/bundles": "GET /_decepticon/bundles",
        "/_decepticon/roe/validate": "POST /_decepticon/roe/validate",
        "/_decepticon/roles/": "GET /_decepticon/roles/{role}/purpose",
        "/threads/{id}/runs/stream": "POST /threads/{id}/runs/stream",
        "/threads/{id}/runs/{run_id}/stream": "GET /threads/{id}/runs/{run_id}/stream",
    }
    tui_blob = "\n".join(
        path.read_text(encoding="utf-8")
        for path in _iter_product_files("clients/tui/src", "clients/shared")
    )
    missing_tui = sorted(
        source
        for source, recorded in tui_needles.items()
        if source in tui_blob and recorded not in text
    )
    assert missing_tui == []

    use_agent = (ROOT / "clients/tui/src/hooks/useAgent.ts").read_text(encoding="utf-8")
    assert "runs.stream" in use_agent
    assert "runs.joinStream" in use_agent
    assert "POST /threads/{id}/runs/stream" in text
    assert "GET /threads/{id}/runs/{run_id}/stream" in text


def test_contract_lists_sdk_methods_stream_modes_and_operator_routes() -> None:
    text = _contract_text()
    sdk_pattern = re.compile(r"\.(assistants|threads|runs)\.([A-Za-z_]+)\s*\(")
    methods: set[str] = set()
    for path in _iter_product_files(
        "clients/tui/src",
        "clients/shared",
        "packages/decepticon/decepticon/mcp_server",
        "packages/decepticon/decepticon/cli",
        "packages/decepticon/decepticon/runtime",
        "packages/decepticon/decepticon/tools/browser/native_run.py",
    ):
        methods.update(
            f"{match.group(1)}.{match.group(2)}"
            for match in sdk_pattern.finditer(path.read_text(encoding="utf-8"))
        )
    missing_methods = sorted(name for name in methods if name not in text)
    assert missing_methods == []

    stream_options = (ROOT / "clients/shared/streaming/src/constants.ts").read_text(
        encoding="utf-8"
    )
    modes = re.search(r"streamMode:\s*\[([^\]]+)\]", stream_options)
    assert modes is not None
    missing_modes = sorted(
        mode.strip().strip("\"'")
        for mode in modes.group(1).split(",")
        if mode.strip().strip("\"'") and mode.strip().strip("\"'") not in text
    )
    assert missing_modes == []

    use_agent = (ROOT / "clients/tui/src/hooks/useAgent.ts").read_text(encoding="utf-8")
    events = set(re.findall(r'event\.event === "([a-z]+)"', use_agent))
    events.update(re.findall(r'event\.event !== "([a-z]+)"', use_agent))
    missing_events = sorted(name for name in events if f"`{name}`" not in text)
    assert missing_events == []

    python_routes = []
    plugins = (ROOT / "packages/decepticon/decepticon/server/plugins_api.py").read_text(
        encoding="utf-8"
    )
    python_routes.extend(re.findall(r'@app\.(?:get|post)\("(/_decepticon/[^"]+)"', plugins))
    operator = (ROOT / "packages/decepticon/decepticon/server/operator_contracts.py").read_text(
        encoding="utf-8"
    )
    python_routes.extend(
        "/_decepticon" + suffix
        for suffix in re.findall(r'@router\.(?:get|post)\("(/[^"]+)"', operator)
    )
    missing_python = sorted(route for route in python_routes if route not in text)
    assert missing_python == []

    quantum_operator = (ROOT / "runtime/quantum-agent/src/operator_api.rs").read_text(
        encoding="utf-8"
    )
    quantum_routes = re.findall(r'"(/_decepticon/[^"]+)"', quantum_operator)
    missing_quantum = sorted(route for route in quantum_routes if route not in text)
    assert missing_quantum == []

    work_service = (ROOT / "runtime/quantum-agent/src/work_service.rs").read_text(encoding="utf-8")
    work_routes = re.findall(r'\.route\(\s*"(/v1/[^"]+)"', work_service)
    missing_work = sorted(route for route in set(work_routes) if route not in text)
    assert missing_work == []


def test_contract_records_gaps_and_does_not_claim_later_stages() -> None:
    text = _contract_text()
    for needle in (
        "engagement_name",
        "thread_id",
        "run_id",
        "after_index",
        "Last-Event-ID",
        "toggle_supported",
        "resolution",
        "/dc/v1",
        "does not add `/dc/v1`",
        "No `/dc/v1` server",
        "messages, tool calls, questions, budget, and",
    ):
        assert needle in text
    changelog = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    assert "A2 runtime contract" not in changelog
