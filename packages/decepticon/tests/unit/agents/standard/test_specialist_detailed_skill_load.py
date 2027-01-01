from __future__ import annotations

import json
from pathlib import Path

from decepticon.agents.middleware_slots import skills_sources_for
from decepticon.agents.standard import ics_operator, supply_chain_operator
from decepticon.backends import make_agent_backend
from decepticon.tools.skills import build_load_skill_tool

_QUANTUM_SOURCES = (
    Path(__file__).resolve().parents[6] / "runtime" / "quantum-agent" / "skill_sources.json"
)

_SUPPLY_CHAIN_CATALOG = "/skills/standard/supply-chain/SKILL.md"
_SUPPLY_CHAIN_METHODS = "/skills/standard/supply-chain/specialist-methods/SKILL.md"
_SUPPLYCHAIN_ROUTING = "/skills/standard/exploit/supplychain/SKILL.md"
_DEP_CONFUSION = "/skills/standard/exploit/supplychain/dep-confusion/SKILL.md"

_ICS_CATALOG = "/skills/standard/ics/SKILL.md"
_ICS_METHODS = "/skills/standard/ics/specialist-methods/SKILL.md"
_ICS_OT_ROUTING = "/skills/standard/exploit/ics-ot/SKILL.md"
_MODBUS = "/skills/standard/exploit/ics-ot/modbus/SKILL.md"

_CICD = "/skills/standard/exploit/cicd/SKILL.md"
_SQLI = "/skills/standard/exploit/web/sqli/SKILL.md"


def _load(sources: list[str], query: str) -> str:
    tool = build_load_skill_tool(make_agent_backend(object()), sources)
    return tool.invoke({"skill_path": query})


def _loaded(result: str) -> bool:
    return not result.startswith("[load_skill error]")


def _quantum_sources(role: str) -> list[str]:
    payload = json.loads(_QUANTUM_SOURCES.read_text())
    return list(payload["roles"][role])


def test_supply_chain_operator_loads_catalog_and_detailed_supplychain_skills() -> None:
    sources = supply_chain_operator._SKILL_SOURCES
    for query in (
        _SUPPLY_CHAIN_CATALOG,
        _SUPPLY_CHAIN_METHODS,
        _SUPPLYCHAIN_ROUTING,
        _DEP_CONFUSION,
        "dep-confusion",
    ):
        assert _loaded(_load(sources, query)), query


def test_ics_operator_loads_catalog_and_detailed_ics_ot_skills() -> None:
    sources = ics_operator._SKILL_SOURCES
    for query in (
        _ICS_CATALOG,
        _ICS_METHODS,
        _ICS_OT_ROUTING,
        _MODBUS,
        "modbus",
    ):
        assert _loaded(_load(sources, query)), query


def test_specialists_reject_the_other_tree_and_unrelated_exploit_skills() -> None:
    supply_chain = supply_chain_operator._SKILL_SOURCES
    ics = ics_operator._SKILL_SOURCES
    for query in (_ICS_OT_ROUTING, _MODBUS, "modbus", _CICD, _SQLI):
        assert not _loaded(_load(supply_chain, query)), query
    for query in (_SUPPLYCHAIN_ROUTING, _DEP_CONFUSION, "dep-confusion", _CICD, _SQLI):
        assert not _loaded(_load(ics, query)), query


def test_exploit_still_loads_both_detailed_trees() -> None:
    sources = skills_sources_for("exploit")
    for query in (_SUPPLYCHAIN_ROUTING, _DEP_CONFUSION, _ICS_OT_ROUTING, _MODBUS):
        assert _loaded(_load(sources, query)), query


def test_quantum_specialist_sources_allow_the_same_detailed_paths() -> None:
    supply_chain = _quantum_sources("supply_chain_operator")
    ics = _quantum_sources("ics_operator")
    exploit = _quantum_sources("exploit")
    for path in (_SUPPLYCHAIN_ROUTING, _DEP_CONFUSION):
        assert any(path.startswith(src.rstrip("/")) for src in supply_chain), path
        assert any(path.startswith(src.rstrip("/")) for src in exploit), path
        assert not any(path.startswith(src.rstrip("/")) for src in ics), path
    for path in (_ICS_OT_ROUTING, _MODBUS):
        assert any(path.startswith(src.rstrip("/")) for src in ics), path
        assert any(path.startswith(src.rstrip("/")) for src in exploit), path
        assert not any(path.startswith(src.rstrip("/")) for src in supply_chain), path
    for path in (_SUPPLY_CHAIN_CATALOG, _SUPPLY_CHAIN_METHODS):
        assert any(path.startswith(src.rstrip("/")) for src in supply_chain), path
    for path in (_ICS_CATALOG, _ICS_METHODS):
        assert any(path.startswith(src.rstrip("/")) for src in ics), path
