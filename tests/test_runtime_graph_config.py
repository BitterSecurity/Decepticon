"""The Blue startup config must be the graph catalog the CLI actually reads."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from scripts.render_langgraph_runtime_config import render_config


def test_runtime_config_preserves_server_settings_and_maps_graph_paths(tmp_path: Path):
    base = tmp_path / "langgraph.json"
    output = tmp_path / "langgraph.runtime.json"
    base.write_text(json.dumps({"graphs": {"old": "old:graph"}, "http": {"app": "api:app"}}))

    render_config(
        base,
        output,
        json.dumps(
            {
                "decepticon": "./decepticon/agents/standard/decepticon.py:graph",
                "autobot": "autobot.agent.autobot:graph",
            }
        ),
        "autobot",
    )

    result = json.loads(output.read_text())
    assert result["http"] == {"app": "api:app"}
    assert result["graphs"] == {
        "decepticon": "./packages/decepticon/decepticon/agents/standard/decepticon.py:graph",
        "autobot": "./scripts/blue_autobot_graph.py:graph",
    }


@pytest.mark.parametrize("inventory", ["{}", '{"autobot":""}', "[]"])
def test_runtime_config_rejects_missing_blue_without_writing(tmp_path: Path, inventory: str):
    base = tmp_path / "langgraph.json"
    output = tmp_path / "langgraph.runtime.json"
    base.write_text('{"graphs":{"decepticon":"old:graph"}}')

    with pytest.raises(ValueError):
        render_config(base, output, inventory, "autobot")

    assert not output.exists()
