"""Failed parallel specialists block their OPPLAN objectives once."""

import json
from types import SimpleNamespace

import pytest
from deepagents.backends import FilesystemBackend
from deepagents.middleware.subagents import CompiledSubAgent, SubAgentMiddleware
from langchain.agents import create_agent
from langchain.agents.middleware import AgentMiddleware
from langchain_core.messages import AIMessage, HumanMessage, ToolMessage
from langchain_core.runnables import Runnable
from langgraph.checkpoint.memory import InMemorySaver

from decepticon.core.subagent_streaming import (
    StreamingRunnable,
    clear_subagent_renderer,
    set_subagent_renderer,
)
from decepticon.middleware.opplan import (
    OPPLANMiddleware,
    OPPLANState,
    merge_delegation_failure_events,
)
from decepticon.middleware.opplan_dispatch import planned_task_tool, validate_task_plan
from decepticon.middleware.search_runtime import SearchRuntimeMiddleware
from decepticon.tools.opplan import _persist_opplan_to_backend, _scoped_opplan_backend

from ..search_v2.helpers import ToolModel


def _objective(identifier: str) -> dict:
    return {
        "id": identifier,
        "phase": "recon",
        "title": identifier,
        "description": "Check the in-scope page",
        "acceptance_criteria": ["One response artifact"],
        "priority": 1,
        "status": "pending",
        "owner": "recon",
    }


class _Seed(AgentMiddleware):
    state_schema = OPPLANState

    def __init__(self, objectives: list[dict]) -> None:
        self.objectives = objectives

    def before_agent(self, state, runtime):
        if state.get("objectives"):
            return None
        return {
            "objectives": self.objectives,
            "plan_revision": 1,
            "workspace_path": "/workspace/engagement",
        }


class _FailingChild(Runnable):
    def __init__(self) -> None:
        self.calls = 0

    def invoke(self, input, config=None, **kwargs):
        raise AssertionError("stream expected")

    async def ainvoke(self, input, config=None, **kwargs):
        raise AssertionError("stream expected")

    def stream(self, input, config=None, **kwargs):
        self.calls += 1
        raise RuntimeError("specialist unavailable")
        yield

    async def astream(self, input, config=None, **kwargs):
        self.calls += 1
        raise RuntimeError("specialist unavailable")
        yield


class _Renderer:
    def on_subagent_start(self, *args, **kwargs): ...
    def on_subagent_end(self, *args, **kwargs): ...


def _saved_plan(backend: FilesystemBackend) -> dict:
    scoped = _scoped_opplan_backend(backend, "/workspace/engagement")
    assert scoped is not None
    result = scoped.read("/workspace/plan/opplan.json")
    assert result.error is None
    assert result.file_data is not None
    return json.loads(result.file_data["content"])


@pytest.mark.asyncio
@pytest.mark.parametrize("async_mode", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("same_objective", [False, True])
async def test_parallel_failures_block_once_and_resume_does_not_reapply(
    tmp_path, same_objective: bool, async_mode: bool
) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    objectives = [_objective("OBJ-1")]
    if not same_objective:
        objectives.append(_objective("OBJ-2"))
    assert (
        _persist_opplan_to_backend(
            backend,
            "/workspace/engagement",
            objectives,
            "",
            "",
            revision=1,
            facts=[],
            strict=True,
            expected_revision=0,
        )
        is None
    )
    child = _FailingChild()
    original = SubAgentMiddleware(
        backend=backend,
        subagents=[
            CompiledSubAgent(
                name="recon",
                description="Recon specialist",
                runnable=StreamingRunnable(child, "recon"),
            )
        ],
    ).tools[0]
    calls = [
        {
            "id": f"call-{index}",
            "name": "task",
            "args": {
                "description": "Fetch one in-scope page",
                "subagent_type": "recon",
                "task_id": "OBJ-1" if same_objective else f"OBJ-{index}",
                "plan_revision": 1,
            },
        }
        for index in (1, 2)
    ]
    graph = create_agent(
        ToolModel(
            responses=[AIMessage(content="", tool_calls=calls), AIMessage(content="Resumed")]
        ),
        tools=[planned_task_tool(original, backend=backend)],
        middleware=[_Seed(objectives), OPPLANMiddleware(backend), SearchRuntimeMiddleware(backend)],
        checkpointer=InMemorySaver(),
    )
    config = {
        "configurable": {
            "thread_id": "parallel-failure",
            "search_policy_version": 2,
            "search_run_id": "parallel-failure-run",
        },
        "recursion_limit": 20,
    }
    token = set_subagent_renderer(_Renderer())
    try:
        if async_mode:
            first = await graph.ainvoke(
                {"messages": [HumanMessage(content="Run recon")]}, config=config
            )
        else:
            first = graph.invoke({"messages": [HumanMessage(content="Run recon")]}, config=config)
    finally:
        clear_subagent_renderer(token)

    assert child.calls == 2
    assert [
        message.status for message in first["messages"] if isinstance(message, ToolMessage)
    ] == ["error", "error"]
    assert first["messages"][-1].text.startswith("[SUBAGENT_FAILURE]")
    assert first["search_state"]
    assert {row["status"] for row in first["objectives"]} == {"blocked"}
    assert first["plan_revision"] == 2
    assert len(first["delegation_failure_handled"]) == 2
    assert _saved_plan(backend)["revision"] == 2
    assert {row["status"] for row in _saved_plan(backend)["objectives"]} == {"blocked"}
    if same_objective:
        notes = _saved_plan(backend)["objectives"][0]["notes"]
        assert "call-1" in notes and "call-2" in notes
    assert validate_task_plan(first, task_id="OBJ-1", plan_revision=2, subagent_type="recon") == (
        "objective OBJ-1 is not executable (blocked)"
    )

    resume_config = {
        **config,
        "configurable": {**config["configurable"], "search_policy_version": -1},
    }
    if async_mode:
        second = await graph.ainvoke(
            {"messages": [HumanMessage(content="Show status")]}, config=resume_config
        )
    else:
        second = graph.invoke(
            {"messages": [HumanMessage(content="Show status")]}, config=resume_config
        )
    assert second["messages"][-1].text == "Resumed"
    assert child.calls == 2
    assert second["plan_revision"] == 2
    assert _saved_plan(backend)["revision"] == 2


def test_revision_conflict_fails_closed_without_overwriting_plan(tmp_path) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    objective = _objective("OBJ-1")
    assert (
        _persist_opplan_to_backend(
            backend,
            "/workspace/engagement",
            [objective],
            "",
            "",
            revision=2,
            facts=[],
            strict=True,
            expected_revision=0,
        )
        is None
    )
    state = {
        "objectives": [objective],
        "workspace_path": "/workspace/engagement",
        "plan_revision": 1,
        "delegation_failure_events": {"call-1": {"task_id": "OBJ-1", "subagent_type": "recon"}},
    }
    result = OPPLANMiddleware(backend).before_model(state, SimpleNamespace(config={}))
    assert result is not None
    assert result["jump_to"] == "end"
    assert "not saved" in result["messages"][0].text
    assert "objectives" not in result
    assert "delegation_failure_handled" not in result
    assert _saved_plan(backend)["revision"] == 2
    assert _saved_plan(backend)["objectives"][0]["status"] == "pending"


def test_failure_call_id_replay_is_idempotent_and_identity_is_stable() -> None:
    event = {"call-1": {"task_id": "OBJ-1", "subagent_type": "recon"}}
    assert merge_delegation_failure_events(event, event) == event
    with pytest.raises(ValueError, match="changed identity"):
        merge_delegation_failure_events(
            event, {"call-1": {"task_id": "OBJ-2", "subagent_type": "recon"}}
        )


def test_completed_objective_failure_fails_closed_without_false_blocked_claim(tmp_path) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    objective = _objective("OBJ-1")
    objective["status"] = "completed"
    state = {
        "objectives": [objective],
        "plan_revision": 1,
        "workspace_path": "/workspace/engagement",
        "delegation_failure_events": {"call-1": {"task_id": "OBJ-1", "subagent_type": "recon"}},
    }
    result = OPPLANMiddleware(backend).before_model(state, SimpleNamespace(config={}))
    assert result is not None
    assert result["jump_to"] == "end"
    assert "could not be recorded as blocked" in result["messages"][0].text
    assert "delegation_failure_handled" not in result


@pytest.mark.parametrize("disk_matches", [True, False])
def test_failure_write_before_checkpoint_reconciles_only_matching_disk(
    tmp_path, disk_matches: bool
) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    objective = _objective("OBJ-1")
    assert (
        _persist_opplan_to_backend(
            backend,
            "/workspace/engagement",
            [objective],
            "",
            "",
            revision=1,
            facts=[],
            strict=True,
            expected_revision=0,
        )
        is None
    )
    state = {
        "objectives": [objective],
        "plan_revision": 1,
        "workspace_path": "/workspace/engagement",
        "delegation_failure_events": {"call-1": {"task_id": "OBJ-1", "subagent_type": "recon"}},
    }
    middleware = OPPLANMiddleware(backend)
    first = middleware.before_model(state, SimpleNamespace(config={}))
    assert first is not None
    assert first["plan_revision"] == 2
    if not disk_matches:
        scoped = _scoped_opplan_backend(backend, "/workspace/engagement")
        assert scoped is not None
        path = "/workspace/plan/opplan.json"
        original = scoped.read(path)
        assert original.file_data is not None
        original_text = original.file_data["content"]
        divergent = json.loads(original_text)
        divergent["objectives"][0]["notes"] = "Different update after the failure"
        assert scoped.edit(path, original_text, json.dumps(divergent)).error is None

    replay = middleware.before_model(state, SimpleNamespace(config={}))
    assert replay is not None
    assert replay["jump_to"] == "end"
    if disk_matches:
        assert replay["plan_revision"] == 2
        assert replay["delegation_failure_handled"] == {"call-1": True}
        assert replay["objectives"] == first["objectives"]
        assert _saved_plan(backend)["revision"] == 2
    else:
        assert "not saved" in replay["messages"][0].text
        assert "delegation_failure_handled" not in replay
        assert _saved_plan(backend)["revision"] == 2
