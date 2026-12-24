import json
from pathlib import Path
from types import SimpleNamespace
from typing import NotRequired

import pytest
from deepagents.backends import FilesystemBackend
from langchain.agents import create_agent
from langchain.agents.middleware.types import InputAgentState
from langchain.tools import ToolRuntime, tool
from langchain_core.messages import AIMessage, HumanMessage, ToolMessage
from langchain_core.runnables import RunnableConfig
from langgraph.checkpoint.memory import InMemorySaver
from langgraph.types import Command
from pydantic import JsonValue

from decepticon.artifacts import (
    ActorContext,
    ArtifactDraft,
    ArtifactError,
    ArtifactKind,
    ArtifactLink,
    ArtifactRegistry,
    CommitRequest,
    DraftUpdate,
    MaterializationError,
    commit,
    create,
    list_artifacts,
    update_draft,
)
from decepticon.middleware import artifact_tools as artifact_tools_module
from decepticon.middleware import search_runtime as runtime_module
from decepticon.middleware import search_tools as search_tools_module
from decepticon.middleware.artifact_tools import persist_artifacts
from decepticon.middleware.search_evidence import (
    SpecialistHandoff,
    candidate_handoff_baselines,
    import_specialist_edits,
)
from decepticon.middleware.search_policy import (
    SearchContractError,
    SearchReceipt,
    SearchSession,
    merge_search_events,
)
from decepticon.middleware.search_runtime import (
    SearchRuntimeMiddleware,
    SearchRuntimeState,
    _document_error,
    get_search_middleware,
)
from decepticon.middleware.search_tools import FinalizeSearchRequest, build_search_tools
from decepticon.workflows import WorkflowCatalog
from decepticon.workflows.legacy import legacy_snapshot
from decepticon_core.contracts.slots import SLOTS_PER_ROLE
from decepticon_core.registry.roles import RoleRegistry

from .helpers import ToolModel
from .test_search_evidence import SCOPE, candidate, verify


def test_premature_final_response_when_search_is_unfinished(tmp_path: Path) -> None:
    model = ToolModel(responses=[AIMessage(content="finished")])
    graph = create_agent(
        model,
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        checkpointer=InMemorySaver(),
    )
    config = {
        "configurable": {
            "thread_id": "internal-directives",
            "search_policy_version": 2,
            "search_run_id": "run-1",
        }
    }
    with pytest.raises(SearchContractError, match="premature closure"):
        graph.invoke(
            {"messages": [HumanMessage(content="Find a verified High vulnerability")]},
            config=config,
        )
    directives = [
        message
        for message in graph.get_state(config).values["messages"]
        if isinstance(message, HumanMessage)
        and str(message.content).startswith("The search has no validated terminal receipt.")
    ]
    assert len(directives) == 3
    assert all(
        message.additional_kwargs.get("decepticon_internal") is True for message in directives
    )


def test_bounded_request_when_search_policy_is_legacy(tmp_path: Path) -> None:
    graph = create_agent(
        ToolModel(responses=[AIMessage(content="bounded answer")]),
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
    )
    result = graph.invoke(
        {"messages": [HumanMessage(content="Explain this finding")]},
        config={"configurable": {"search_policy_version": 1}},
    )
    assert result["messages"][-1].content == "bounded answer"
    assert "search_state" not in result


def test_old_objective_checkpoint_retains_legacy_search_goal(tmp_path: Path) -> None:
    selected = WorkflowCatalog.default().resolve("red-team")
    legacy = legacy_snapshot(selected)
    assert legacy.document.metadata.search_goal is None
    graph = create_agent(
        ToolModel(responses=[AIMessage(content="Continue legacy objectives")]),
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        state_schema=GoalState,
    )
    result = graph.invoke(
        {
            "messages": [HumanMessage(content="Resume the existing objective")],
            "objectives": [{"id": "OBJ-01", "status": "pending"}],
            "workflow_snapshot": legacy.model_dump_json(),
        },
        config={"configurable": {"thread_id": "legacy-thread"}},
    )
    assert result["messages"][-1].content == "Continue legacy objectives"
    assert "search_state" not in result


def test_budget_stop_when_report_committed_and_results_reviewed(tmp_path: Path) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    registry = create(
        ArtifactRegistry(),
        ArtifactDraft(
            kind=ArtifactKind.ASSESSMENT_REPORT,
            title="Assessment",
            slug="security-assessment-report",
            body="## Conclusion\nHigh goal not met; runtime dispatch budget exhausted.",
        ),
        "report",
    )
    report = list_artifacts(registry)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=report.document_uuid,
            expected_revision=0,
            operation_key="report-commit",
            reason="budget stop",
        ),
        ActorContext(actor="system", role="decepticon"),
    )
    registry = persist_artifacts(registry, backend, "/workspace/engagement")
    responses = [
        AIMessage(content="premature"),
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "review",
                    "name": "review_search",
                    "args": {
                        "request": {
                            "plan_revision": 0,
                            "rationale": "One returned experiment consumed the dispatch budget; no pending objectives.",
                        }
                    },
                }
            ],
        ),
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "finalize",
                    "name": "finalize_search",
                    "args": {
                        "request": {
                            "disposition": "budget_exhausted",
                            "report_document_uuid": str(report.document_uuid),
                            "plan_revision": 0,
                            "reason": "Runtime dispatch limit reached without a High finding",
                        }
                    },
                }
            ],
        ),
        AIMessage(content="Budget exhausted; High goal unmet."),
    ]
    graph = create_agent(
        ToolModel(responses=responses),
        middleware=[SearchRuntimeMiddleware(backend)],
        checkpointer=InMemorySaver(),
    )
    config = {
        "recursion_limit": 16,
        "configurable": {
            "thread_id": "thread-1",
            "search_policy_version": 2,
            "search_run_id": "run-1",
        },
    }
    session = SearchSession(
        thread_id="thread-1", run_id="run-1", started_at="2026-10-18T00:00:00Z", max_dispatches=1
    )
    graph.update_state(
        config,
        {
            "artifact_registry": registry.model_dump_json(),
            "search_state": session.model_dump_json(),
            "search_task_events": {"run-1:experiment": "OBJ-01"},
        },
        as_node="tools",
    )
    assert json.loads(graph.get_state(config).values["artifact_registry"])["materialized"] is True
    result = graph.invoke({"messages": [HumanMessage(content="Continue search")]}, config=config)
    receipt = json.loads(result["search_receipt"])
    assert receipt["disposition"] == "budget_exhausted"
    assert receipt["goal_finding_uuids"] == []
    assert (
        receipt["report_sha256"]
        == registry.artifacts[str(report.document_uuid)].revisions[-1].markdown_sha256
    )
    assert json.loads(result["search_state"])["status"] == "terminal"


def test_search_exhausted_reports_unresolved_documents_and_accepts_committed_resolution(
    tmp_path: Path,
) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    registry = ArtifactRegistry()
    hypothesis_draft = ArtifactDraft(
        kind=ArtifactKind.HYPOTHESIS,
        title="Check alternate path",
        slug="alternate-path",
        body="The alternate path remains untested.",
    )
    registry = create(registry, hypothesis_draft, "hypothesis")
    hypothesis = list_artifacts(registry)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=hypothesis.document_uuid,
            expected_revision=0,
            operation_key="hypothesis-initial",
            reason="Register candidate",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    registry = create(
        registry,
        ArtifactDraft(
            kind=ArtifactKind.ASSESSMENT_REPORT,
            title="Assessment",
            slug="security-assessment-report",
            body="## Conclusion\nNo verified goal; alternate path refuted.",
        ),
        "report",
    )
    report = list_artifacts(registry, ArtifactKind.ASSESSMENT_REPORT)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=report.document_uuid,
            expected_revision=0,
            operation_key="report-commit",
            reason="Record negative assessment",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    registry = persist_artifacts(registry, backend, "/workspace/engagement")
    resolved_draft = hypothesis_draft.model_copy(update={"metadata": {"status": "refuted"}})
    finalize_args = {
        "request": {
            "disposition": "search_exhausted",
            "report_document_uuid": str(report.document_uuid),
            "plan_revision": 0,
            "reason": "The reviewed alternative was refuted",
        }
    }
    responses = [
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "review",
                    "name": "review_search",
                    "args": {
                        "request": {
                            "plan_revision": 0,
                            "rationale": "The returned experiment refuted the only candidate path.",
                        }
                    },
                }
            ],
        ),
        AIMessage(
            content="",
            tool_calls=[{"id": "first-finalize", "name": "finalize_search", "args": finalize_args}],
        ),
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "edit-hypothesis",
                    "name": "edit_artifact",
                    "args": {
                        "update": {
                            "document_uuid": str(hypothesis.document_uuid),
                            "expected_draft_version": 1,
                            "draft": resolved_draft.model_dump(mode="json"),
                        }
                    },
                }
            ],
        ),
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "commit-hypothesis",
                    "name": "commit_artifact",
                    "args": {
                        "request": {
                            "document_uuid": str(hypothesis.document_uuid),
                            "expected_revision": 1,
                            "operation_key": "hypothesis-refuted",
                            "reason": "The experiment refuted the candidate",
                        }
                    },
                }
            ],
        ),
        AIMessage(
            content="",
            tool_calls=[{"id": "finalize", "name": "finalize_search", "args": finalize_args}],
        ),
        AIMessage(content="Search exhausted with the candidate refuted."),
    ]
    graph = create_agent(
        ToolModel(responses=responses),
        middleware=[SearchRuntimeMiddleware(backend)],
        state_schema=GoalState,
        checkpointer=InMemorySaver(),
    )
    config = {
        "recursion_limit": 80,
        "configurable": {
            "thread_id": "search-exhausted-thread",
            "search_policy_version": 2,
            "search_run_id": "run-1",
        },
    }
    session = SearchSession(
        thread_id="search-exhausted-thread",
        run_id="run-1",
        started_at="2026-12-15T00:00:00Z",
    )
    graph.update_state(
        config,
        {
            "artifact_registry": registry.model_dump_json(),
            "search_state": session.model_dump_json(),
            "search_task_events": {"run-1:experiment": "OBJ-01"},
            "workspace_path": "/workspace/engagement",
        },
        as_node="tools",
    )
    result = graph.invoke({"messages": [HumanMessage(content="Close the reviewed search")]}, config)
    rejection = next(
        message
        for message in result["messages"]
        if isinstance(message, ToolMessage) and message.tool_call_id == "first-finalize"
    )
    assert rejection.status == "error"
    assert str(hypothesis.document_uuid) in rejection.text
    assert "metadata.status" in rejection.text
    assert "edit_artifact" in rejection.text and "commit_artifact" in rejection.text
    assert json.loads(result["search_receipt"])["disposition"] == "search_exhausted"
    resolved = ArtifactRegistry.model_validate_json(result["artifact_registry"])
    final_hypothesis = resolved.artifacts[str(hypothesis.document_uuid)]
    assert final_hypothesis.revisions[-1].draft.metadata["status"] == "refuted"


def test_search_exhausted_bounds_blockers_and_handles_invalid_status(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    registry = ArtifactRegistry()
    hypotheses = []
    for index in range(13):
        registry = create(
            registry,
            ArtifactDraft(
                kind=ArtifactKind.HYPOTHESIS,
                title=f"Candidate {index}",
                slug=f"candidate-{index}",
                body="Candidate outcome",
                metadata={"status": ["refuted"]} if index == 0 else {},
            ),
            f"hypothesis-{index}",
        )
        hypothesis = list_artifacts(registry, ArtifactKind.HYPOTHESIS)[-1]
        hypotheses.append(hypothesis.document_uuid)
        registry = commit(
            registry,
            CommitRequest(
                document_uuid=hypothesis.document_uuid,
                expected_revision=0,
                operation_key=f"commit-hypothesis-{index}",
                reason="Record candidate",
            ),
            ActorContext(actor="decepticon", role="decepticon"),
        )
    registry = create(
        registry,
        ArtifactDraft(
            kind=ArtifactKind.ASSESSMENT_REPORT,
            title="Assessment",
            slug="security-assessment-report",
            body="No verified goal.",
        ),
        "report",
    )
    report = list_artifacts(registry, ArtifactKind.ASSESSMENT_REPORT)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=report.document_uuid,
            expected_revision=0,
            operation_key="commit-report",
            reason="Record assessment",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    registry = persist_artifacts(registry, backend, "/workspace/engagement")
    session = SearchSession(
        thread_id="thread-1",
        run_id="run-1",
        started_at="2026-12-15T00:00:00Z",
        reviewed_task_ids=("run-1:experiment",),
    )
    runtime = SimpleNamespace(
        state={
            "artifact_registry": registry.model_dump_json(),
            "search_state": session.model_dump_json(),
            "search_task_events": {"run-1:experiment": "OBJ-01"},
            "workspace_path": "/workspace/engagement",
            "objectives": [],
            "plan_revision": 0,
        },
        tool_call_id="finalize",
    )
    monkeypatch.setattr(search_tools_module, "get_config", lambda: {})
    finalize = next(tool for tool in build_search_tools(backend) if tool.name == "finalize_search")
    assert finalize.func is not None
    result = finalize.func(
        FinalizeSearchRequest(
            disposition="search_exhausted",
            report_document_uuid=report.document_uuid,
            plan_revision=0,
            reason="All candidate paths reviewed",
        ),
        runtime,
    )
    assert result.update is not None
    error = result.update["messages"][0]
    assert error.status == "error"
    assert "13 candidate document(s)" in error.text
    assert str(hypotheses[0]) in error.text
    assert "invalid list" in error.text
    assert str(hypotheses[11]) in error.text
    assert str(hypotheses[12]) not in error.text
    assert "1 more: inspect_artifacts" in error.text


def test_parallel_search_returns_when_events_arrive_together() -> None:
    merged = merge_search_events({"run:a": "OBJ-01"}, {"run:b": "OBJ-02"})
    assert merged == {"run:a": "OBJ-01", "run:b": "OBJ-02"}
    with pytest.raises(SearchContractError, match="reassigned"):
        merge_search_events(merged, {"run:a": "OTHER"})


class GoalState(SearchRuntimeState):
    objectives: NotRequired[list[dict[str, JsonValue]]]
    workspace_path: NotRequired[str]
    workflow_snapshot: NotRequired[str]


@pytest.mark.parametrize("run_id", ["run", "new-run"])
def test_goal_receipt_requires_current_independent_verdict(tmp_path: Path, run_id: str) -> None:
    registry, scoped = candidate(tmp_path)
    registry = verify(registry, scoped)
    finding = list_artifacts(registry)[0]
    registry = create(
        registry,
        ArtifactDraft(
            kind=ArtifactKind.ASSESSMENT_REPORT,
            title="Assessment",
            slug="security-assessment-report",
            body="## Summary\nIndependent High finding and completed fixture mission.",
            links=(
                ArtifactLink(
                    relation="reports",
                    document_uuid=finding.document_uuid,
                    revision=finding.revision,
                    content_hash=finding.revisions[-1].content_hash,
                ),
            ),
        ),
        "assessment",
    )
    report = list_artifacts(registry, ArtifactKind.ASSESSMENT_REPORT)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=report.document_uuid,
            expected_revision=0,
            operation_key="freeze-report",
            reason="final report",
        ),
        ActorContext(actor="orchestrator", role="decepticon"),
    )
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    registry = persist_artifacts(registry, backend, "/workspace/engagement")
    responses = [
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "finalize",
                    "name": "finalize_search",
                    "args": {
                        "request": {
                            "disposition": "goal_met",
                            "report_document_uuid": str(report.document_uuid),
                            "plan_revision": 0,
                            "reason": "Scoped independent proof and mandatory work complete",
                        }
                    },
                }
            ],
        ),
        *[AIMessage(content="Assessment complete") for _ in range(4)],
    ]
    graph = create_agent(
        ToolModel(responses=responses),
        middleware=[SearchRuntimeMiddleware(backend)],
        state_schema=GoalState,
        checkpointer=InMemorySaver(),
    )
    config = {
        "recursion_limit": 20,
        "configurable": {
            "thread_id": "goal-thread",
            "search_policy_version": 2,
            "search_run_id": run_id,
            "research_scope_digest": SCOPE,
        },
    }
    session = SearchSession(
        thread_id="goal-thread", run_id=run_id, started_at="2026-10-18T00:00:00Z"
    )
    graph.update_state(
        config,
        {
            "artifact_registry": registry.model_dump_json(),
            "search_state": session.model_dump_json(),
            "workspace_path": "/workspace/engagement",
            "objectives": [{"id": "OBJ-01", "status": "completed"}],
        },
        as_node="tools",
    )
    if run_id == "run":
        result = graph.invoke(
            {"messages": [HumanMessage(content="Finalize the reviewed search")]}, config=config
        )
        receipt = json.loads(result["search_receipt"])
        assert receipt["disposition"] == "goal_met"
        assert receipt["goal_finding_uuids"] == [str(finding.document_uuid)]
        assert (
            receipt["report_sha256"]
            == registry.artifacts[str(report.document_uuid)].revisions[-1].markdown_sha256
        )
    else:
        with pytest.raises(SearchContractError, match="premature closure"):
            graph.invoke(
                {"messages": [HumanMessage(content="Reuse the old report in a new search")]},
                config=config,
            )
        assert not graph.get_state(config).values.get("search_receipt")


def test_failed_verifier_return_cannot_commit_partial_document_edits(tmp_path: Path) -> None:
    registry, scoped = candidate(tmp_path)
    finding = list_artifacts(registry)[0]

    @tool(description="Fixture verifier that fails after writing a partial draft")
    def task(subagent_type: str, description: str, runtime: ToolRuntime) -> Command[str]:
        scoped.edit(
            "/workspace/" + finding.current_path,
            '"verification_status": "unverified"',
            '"verification_status": "verified"',
        )
        return Command(
            update={
                "messages": [
                    ToolMessage(
                        content="Verifier failed before completing proof",
                        status="error",
                        tool_call_id=runtime.tool_call_id or "",
                    )
                ]
            }
        )

    responses = [
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "failed-verifier",
                    "name": "task",
                    "args": {
                        "subagent_type": "finding_verifier",
                        "description": finding.current_path,
                    },
                }
            ],
        ),
        *[AIMessage(content="Cannot finalize") for _ in range(4)],
    ]
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    graph = create_agent(
        ToolModel(responses=responses),
        tools=[task],
        middleware=[SearchRuntimeMiddleware(backend)],
        state_schema=GoalState,
        checkpointer=InMemorySaver(),
    )
    config = {
        "recursion_limit": 20,
        "configurable": {
            "thread_id": "failed-thread",
            "search_policy_version": 2,
            "search_run_id": "run",
        },
    }
    session = SearchSession(
        thread_id="failed-thread", run_id="run", started_at="2026-10-18T00:00:00Z"
    )
    graph.update_state(
        config,
        {
            "artifact_registry": registry.model_dump_json(),
            "search_state": session.model_dump_json(),
            "workspace_path": "/workspace/engagement",
        },
        as_node="tools",
    )
    with pytest.raises(SearchContractError, match="premature closure"):
        graph.invoke({"messages": [HumanMessage(content="Verify the candidate")]}, config=config)
    state = graph.get_state(config).values
    saved = ArtifactRegistry.model_validate_json(state["artifact_registry"])
    assert list_artifacts(saved)[0].revision == 1
    assert list_artifacts(saved)[0].draft.metadata["verification_status"] == "unverified"
    assert "run:failed-verifier" in state["search_task_events"]
    restored = scoped.read("/workspace/" + finding.current_path)
    assert restored.file_data is not None
    assert restored.file_data["content"] == finding.revisions[-1].markdown


def test_imported_verifier_revision_survives_publication_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry, scoped = candidate(tmp_path)
    imported = verify(registry, scoped)
    assert list_artifacts(imported)[0].revision > list_artifacts(registry)[0].revision
    monkeypatch.setattr(runtime_module, "get_config", lambda: {"configurable": {}})
    monkeypatch.setattr(runtime_module, "import_specialist_edits", lambda *_args: imported)

    def fail_publication(*_args: object) -> ArtifactRegistry:
        raise MaterializationError("findings/view.md", "fixture backend unavailable")

    monkeypatch.setattr(runtime_module, "persist_artifacts", fail_publication)
    session = SearchSession(thread_id="retry", run_id="run", started_at="2026-10-18T00:00:00Z")
    request = SimpleNamespace(
        tool_call={
            "name": "task",
            "id": "verifier",
            "args": {
                "subagent_type": "finding_verifier",
                "task_id": "OBJ-01",
            },
        },
        state={
            "search_state": session.model_dump_json(),
            "artifact_registry": registry.model_dump_json(),
            "workspace_path": "/workspace/engagement",
        },
    )
    result = SearchRuntimeMiddleware(
        FilesystemBackend(
            root_dir=tmp_path,
            virtual_mode=True,
        )
    )._returned(request, ToolMessage(content="done", tool_call_id="verifier"))
    assert isinstance(result, Command)
    assert result.update is not None
    saved = ArtifactRegistry.model_validate_json(result.update["artifact_registry"])
    assert saved == imported
    assert result.update["messages"][0].status == "error"


def test_failed_nonwriter_restores_document_without_registry_write(tmp_path: Path) -> None:
    registry, scoped = candidate(tmp_path)
    finding = list_artifacts(registry)[0]
    scoped.edit(
        "/workspace/" + finding.current_path,
        '"verification_status": "unverified"',
        '"verification_status": "verified"',
    )
    session = SearchSession(thread_id="recon", run_id="run", started_at="2026-10-18T00:00:00Z")
    request = SimpleNamespace(
        tool_call={"name": "task", "id": "recon", "args": {"subagent_type": "recon"}},
        state={
            "search_state": session.model_dump_json(),
            "artifact_registry": registry.model_dump_json(),
            "workspace_path": "/workspace/engagement",
        },
    )
    result = SearchRuntimeMiddleware(
        FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    )._returned(request, ToolMessage(content="failed", status="error", tool_call_id="recon"))
    assert isinstance(result, Command)
    assert result.update is not None
    assert "artifact_registry" not in result.update
    view = scoped.read("/workspace/" + finding.current_path)
    assert view.file_data is not None
    assert view.file_data["content"] == finding.revisions[-1].markdown


def test_rejected_specialist_import_restores_document(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry, scoped = candidate(tmp_path)
    finding = list_artifacts(registry)[0]
    scoped.edit(
        "/workspace/" + finding.current_path,
        '"verification_status": "unverified"',
        '"verification_status": "verified"',
    )
    monkeypatch.setattr(runtime_module, "get_config", lambda: {"configurable": {}})

    def reject_import(*_args: object) -> ArtifactRegistry:
        raise ArtifactError("unbound specialist edit")

    monkeypatch.setattr(runtime_module, "import_specialist_edits", reject_import)
    session = SearchSession(thread_id="verify", run_id="run", started_at="2026-10-18T00:00:00Z")
    request = SimpleNamespace(
        tool_call={"name": "task", "id": "verify", "args": {"subagent_type": "finding_verifier"}},
        state={
            "search_state": session.model_dump_json(),
            "artifact_registry": registry.model_dump_json(),
            "workspace_path": "/workspace/engagement",
        },
    )
    result = SearchRuntimeMiddleware(
        FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    )._returned(request, ToolMessage(content="done", tool_call_id="verify"))
    assert isinstance(result, Command)
    assert result.update is not None
    assert result.update["messages"][0].status == "error"
    view = scoped.read("/workspace/" + finding.current_path)
    assert view.file_data is not None
    assert view.file_data["content"] == finding.revisions[-1].markdown


def test_failed_writer_restoration_blocks_dispatch_until_retry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry, scoped = candidate(tmp_path)
    finding = list_artifacts(registry)[0]
    scoped.edit(
        "/workspace/" + finding.current_path,
        '"verification_status": "unverified"',
        '"verification_status": "verified"',
    )
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    middleware = SearchRuntimeMiddleware(backend)
    session = SearchSession(thread_id="retry", run_id="run", started_at="2026-10-18T00:00:00Z")

    def fail_restoration(*_args: object) -> ArtifactRegistry:
        raise MaterializationError(finding.current_path, "fixture backend unavailable")

    monkeypatch.setattr(runtime_module, "persist_artifacts", fail_restoration)
    request = SimpleNamespace(
        tool_call={
            "name": "task",
            "id": "failed",
            "args": {
                "subagent_type": "finding_verifier",
                "task_id": "OBJ-01",
            },
        },
        state={
            "search_state": session.model_dump_json(),
            "artifact_registry": registry.model_dump_json(),
            "workspace_path": "/workspace/engagement",
        },
    )
    returned = middleware._returned(
        request,
        ToolMessage(
            content="verifier failed",
            status="error",
            tool_call_id="failed",
        ),
    )
    assert isinstance(returned, Command) and returned.update is not None
    pending = ArtifactRegistry.model_validate_json(returned.update["artifact_registry"])
    assert not pending.materialized
    next_call = {
        "id": "next",
        "name": "task",
        "args": {
            "subagent_type": "finding_verifier",
            "description": finding.current_path,
        },
    }
    next_state = {
        "search_state": session.model_dump_json(),
        "artifact_registry": pending.model_dump_json(),
        "messages": [AIMessage(content="", tool_calls=[next_call])],
    }
    blocked = middleware._guard(SimpleNamespace(tool_call=next_call, state=next_state))
    assert isinstance(blocked, ToolMessage)
    assert blocked.status == "error" and "publish_artifacts" in blocked.text
    restored = persist_artifacts(pending, backend, "/workspace/engagement")
    assert restored.materialized
    next_state["artifact_registry"] = restored.model_dump_json()
    assert middleware._guard(SimpleNamespace(tool_call=next_call, state=next_state)) is None
    view = scoped.read("/workspace/" + finding.current_path)
    assert view.file_data is not None
    assert view.file_data["content"] == finding.revisions[-1].markdown


def test_parallel_failed_recon_tasks_do_not_write_registry(tmp_path: Path) -> None:
    @tool(description="Fixture recon task that fails")
    def task(subagent_type: str, description: str, runtime: ToolRuntime) -> Command[str]:
        return Command(
            update={
                "messages": [
                    ToolMessage(
                        content=description,
                        status="error",
                        tool_call_id=runtime.tool_call_id or "",
                    )
                ]
            }
        )

    response = AIMessage(
        content="",
        tool_calls=[
            {
                "id": "recon-one",
                "name": "task",
                "args": {"subagent_type": "recon", "description": "first"},
            },
            {
                "id": "recon-two",
                "name": "task",
                "args": {"subagent_type": "recon", "description": "second"},
            },
        ],
    )
    graph = create_agent(
        ToolModel(responses=[response, *[AIMessage(content="Continue") for _ in range(4)]]),
        tools=[task],
        state_schema=SearchRuntimeState,
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        checkpointer=InMemorySaver(),
    )
    config = {
        "recursion_limit": 20,
        "configurable": {
            "thread_id": "recon-thread",
            "search_policy_version": 2,
            "search_run_id": "run",
        },
    }
    with pytest.raises(SearchContractError, match="premature closure"):
        graph.invoke({"messages": [HumanMessage(content="Review the target")]}, config=config)
    state = graph.get_state(config).values
    assert state["search_task_events"] == {"run:recon-one": "", "run:recon-two": ""}
    assert "artifact_registry" not in state


def test_parallel_failed_recon_restoration_errors_merge_receipts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry, _ = candidate(tmp_path)

    def unavailable(*_args: object) -> ArtifactRegistry:
        raise MaterializationError("findings/view.md", "backend unavailable")

    monkeypatch.setattr(runtime_module, "persist_artifacts", unavailable)

    @tool(description="Fixture failed recon task")
    def task(subagent_type: str, description: str, runtime: ToolRuntime) -> Command[str]:
        return Command(
            update={
                "messages": [
                    ToolMessage(
                        content=description,
                        status="error",
                        tool_call_id=runtime.tool_call_id or "",
                    )
                ]
            }
        )

    response = AIMessage(
        content="",
        tool_calls=[
            {
                "id": "recon-one",
                "name": "task",
                "args": {"subagent_type": "recon", "description": "first"},
            },
            {
                "id": "recon-two",
                "name": "task",
                "args": {"subagent_type": "recon", "description": "second"},
            },
        ],
    )
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    middleware = SearchRuntimeMiddleware(backend)
    graph = create_agent(
        ToolModel(responses=[response, *[AIMessage(content="Continue") for _ in range(4)]]),
        tools=[task],
        middleware=[middleware],
        state_schema=GoalState,
        checkpointer=InMemorySaver(),
    )
    config = {
        "recursion_limit": 20,
        "configurable": {
            "thread_id": "parallel-recovery",
            "search_policy_version": 2,
            "search_run_id": "run",
        },
    }
    session = SearchSession(
        thread_id="parallel-recovery", run_id="run", started_at="2026-10-18T00:00:00Z"
    )
    graph.update_state(
        config,
        {
            "artifact_registry": registry.model_dump_json(),
            "search_state": session.model_dump_json(),
            "workspace_path": "/workspace/engagement",
        },
        as_node="tools",
    )
    with pytest.raises(SearchContractError, match="premature closure"):
        graph.invoke({"messages": [HumanMessage(content="Review the target")]}, config=config)
    state = graph.get_state(config).values
    assert ArtifactRegistry.model_validate_json(state["artifact_registry"]) == registry
    assert state["search_recovery_events"] == {"run:recon-one": False, "run:recon-two": False}
    next_call = {"id": "next", "name": "task", "args": {"subagent_type": "recon"}}
    state["messages"] = [AIMessage(content="", tool_calls=[next_call])]
    blocked = middleware._guard(SimpleNamespace(tool_call=next_call, state=state))
    assert isinstance(blocked, ToolMessage)
    assert "publish_artifacts" in blocked.text
    publish_request = SimpleNamespace(tool_call={"name": "publish_artifacts"}, state=state)
    publish_runtime = SimpleNamespace(state=state, tool_call_id="publish")
    monkeypatch.setattr(artifact_tools_module, "persist_artifacts", unavailable)
    failed_retry = artifact_tools_module.publish_artifact(registry, publish_runtime, backend)
    assert failed_retry.update is not None
    assert failed_retry.update["messages"][0].status == "error"
    still_pending = middleware._returned(publish_request, failed_retry)
    assert isinstance(still_pending, Command) and still_pending.update is not None
    assert "search_recovery_events" not in still_pending.update
    state["artifact_registry"] = still_pending.update["artifact_registry"]
    blocked = middleware._guard(SimpleNamespace(tool_call=next_call, state=state))
    assert isinstance(blocked, ToolMessage)
    assert "publish_artifacts" in blocked.text
    monkeypatch.setattr(runtime_module, "persist_artifacts", persist_artifacts)
    monkeypatch.setattr(artifact_tools_module, "persist_artifacts", persist_artifacts)
    successful_retry = artifact_tools_module.publish_artifact(registry, publish_runtime, backend)
    cleared = middleware._returned(publish_request, successful_retry)
    assert isinstance(cleared, Command) and cleared.update is not None
    assert cleared.update["search_recovery_events"] == {
        "run:recon-one": True,
        "run:recon-two": True,
    }
    state["search_recovery_events"].update(cleared.update["search_recovery_events"])
    state["artifact_registry"] = cleared.update["artifact_registry"]
    after_recovery = middleware._guard(SimpleNamespace(tool_call=next_call, state=state))
    assert after_recovery is None or "Document restoration pending" not in after_recovery.text


def test_plan_mutation_and_finalization_cannot_share_a_tool_batch(tmp_path: Path) -> None:
    mutations: list[str] = []

    @tool(description="Fixture OPPLAN writer")
    def commit_opplan() -> str:
        mutations.append("committed")
        return "committed"

    response = AIMessage(
        content="",
        tool_calls=[
            {"id": "plan", "name": "commit_opplan", "args": {}},
            {
                "id": "finalize",
                "name": "finalize_search",
                "args": {
                    "request": {
                        "disposition": "blocked",
                        "report_document_uuid": "a6fa49f6-9d1c-4d1b-875f-5270df9e32a7",
                        "plan_revision": 0,
                        "reason": "Blocked",
                    }
                },
            },
        ],
    )
    graph = create_agent(
        ToolModel(responses=[response, *[AIMessage(content="Finished") for _ in range(4)]]),
        tools=[commit_opplan],
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        checkpointer=InMemorySaver(),
    )
    config = {
        "recursion_limit": 20,
        "configurable": {
            "thread_id": "batch-thread",
            "search_policy_version": 2,
            "search_run_id": "batch-run",
        },
    }
    with pytest.raises(SearchContractError, match="premature closure"):
        graph.invoke(
            {"messages": [HumanMessage(content="Close search while changing OPPLAN")]},
            config=config,
        )
    assert mutations == []
    errors = [
        message
        for message in graph.get_state(config).values["messages"]
        if isinstance(message, ToolMessage)
    ]
    assert len(errors) == 2
    assert all(message.status == "error" and "Serialize" in message.text for message in errors)


def test_bugclaw_validator_cannot_write_alongside_another_task(tmp_path: Path) -> None:
    executed: list[str] = []

    @tool(description="Fixture specialist task")
    def task(subagent_type: str, description: str) -> str:
        executed.append(subagent_type)
        return description

    response = AIMessage(
        content="",
        tool_calls=[
            {
                "id": "validator",
                "name": "task",
                "args": {"subagent_type": "bugclaw_validator", "description": "Check finding"},
            },
            {
                "id": "other",
                "name": "task",
                "args": {"subagent_type": "recon", "description": "Inspect scope"},
            },
        ],
    )
    graph = create_agent(
        ToolModel(responses=[response, *[AIMessage(content="Continue") for _ in range(4)]]),
        tools=[task],
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        checkpointer=InMemorySaver(),
    )
    config = {
        "recursion_limit": 20,
        "configurable": {
            "thread_id": "validator-thread",
            "search_policy_version": 2,
            "search_run_id": "run",
        },
    }
    with pytest.raises(SearchContractError, match="premature closure"):
        graph.invoke({"messages": [HumanMessage(content="Review the candidate")]}, config=config)
    assert executed == []
    errors = [
        message
        for message in graph.get_state(config).values["messages"]
        if isinstance(message, ToolMessage)
    ]
    assert len(errors) == 2
    assert all(message.status == "error" and "Serialize" in message.text for message in errors)


@pytest.mark.parametrize("use_async", [False, True])
@pytest.mark.asyncio
async def test_verifier_task_rejects_workspace_prefill_before_dispatch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, use_async: bool
) -> None:
    registry, scoped = candidate(tmp_path)
    finding = list_artifacts(registry, ArtifactKind.FINDING)[0]
    scoped.edit(
        "/workspace/" + finding.current_path,
        '"verification_status": "unverified"',
        '"verification_status": "verified"',
    )
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    middleware = SearchRuntimeMiddleware(backend)
    monkeypatch.setattr(middleware, "_enabled", lambda _state: True)
    monkeypatch.setattr(
        runtime_module,
        "get_config",
        lambda: {"configurable": {"research_scope_digest": SCOPE}},
    )
    request = SimpleNamespace(
        tool_call={
            "id": "verifier-task",
            "name": "task",
            "args": {"subagent_type": "finding_verifier", "description": finding.current_path},
        },
        state={
            "messages": [
                AIMessage(
                    content="",
                    tool_calls=[
                        {
                            "id": "verifier-task",
                            "name": "task",
                            "args": {
                                "subagent_type": "finding_verifier",
                                "description": finding.current_path,
                            },
                        }
                    ],
                )
            ],
            "search_state": SearchSession(
                thread_id="prefill", run_id="run", started_at="2026-12-15T00:00:00Z"
            ).model_dump_json(),
            "artifact_registry": registry.model_dump_json(),
            "workspace_path": "/workspace/engagement",
        },
    )
    invoked = False

    def handler(_request: object) -> ToolMessage:
        nonlocal invoked
        invoked = True
        return ToolMessage(content="Verifier returned unchanged", tool_call_id="verifier-task")

    async def async_handler(_request: object) -> ToolMessage:
        return handler(_request)

    result = (
        await middleware.awrap_tool_call(request, async_handler)
        if use_async
        else middleware.wrap_tool_call(request, handler)
    )
    assert isinstance(result, ToolMessage)
    assert result.status == "error"
    assert "publish_artifacts" in result.text
    assert not invoked


def test_verifier_task_serializes_with_workspace_tools(tmp_path: Path) -> None:
    middleware = SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    calls = [
        {"id": "verifier", "name": "task", "args": {"subagent_type": "finding_verifier"}},
        {"id": "workspace", "name": "execute", "args": {"command": "true"}},
    ]
    request = SimpleNamespace(
        tool_call=calls[0],
        state={
            "messages": [AIMessage(content="", tool_calls=calls)],
            "search_state": SearchSession(
                thread_id="concurrent", run_id="run", started_at="2026-12-15T00:00:00Z"
            ).model_dump_json(),
        },
    )
    result = middleware._guard(request)
    assert isinstance(result, ToolMessage)
    assert result.status == "error"
    assert "Serialize verifier" in result.text


def test_guard_rejections_carry_machine_readable_reason(tmp_path: Path) -> None:
    middleware = SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    calls = [
        {"id": "first", "name": "commit_opplan", "args": {}},
        {"id": "second", "name": "review_search", "args": {}},
    ]
    session = SearchSession(
        thread_id="guard-reason", run_id="run", started_at="2026-12-15T00:00:00Z"
    )
    state = {
        "messages": [AIMessage(content="", tool_calls=calls)],
        "search_state": session.model_dump_json(),
    }
    blocked = middleware._guard(SimpleNamespace(tool_call=calls[0], state=state))
    assert isinstance(blocked, ToolMessage)
    assert blocked.status == "error"
    assert blocked.text.startswith("[SEARCH_GUARD:serialize_mutation] ")
    assert blocked.additional_kwargs["search_guard"] == {"reason": "serialize_mutation"}

    task_call = {"id": "task", "name": "task", "args": {"subagent_type": "recon"}}
    review_state = {
        "messages": [AIMessage(content="", tool_calls=[task_call])],
        "search_state": session.model_dump_json(),
        "search_task_events": {"run:task-one": "returned"},
    }
    review_blocked = middleware._guard(SimpleNamespace(tool_call=task_call, state=review_state))
    assert isinstance(review_blocked, ToolMessage)
    assert review_blocked.text.startswith("[SEARCH_GUARD:review_required] ")

    verifier_calls = [
        {"id": "verifier", "name": "task", "args": {"subagent_type": "finding_verifier"}},
        {"id": "other", "name": "task", "args": {"subagent_type": "recon"}},
    ]
    verifier_state = {
        "messages": [AIMessage(content="", tool_calls=verifier_calls)],
        "search_state": session.model_dump_json(),
    }
    verifier_blocked = middleware._guard(
        SimpleNamespace(tool_call=verifier_calls[0], state=verifier_state)
    )
    assert isinstance(verifier_blocked, ToolMessage)
    assert verifier_blocked.text.startswith("[SEARCH_GUARD:serialize_verifier] ")


def test_registered_orchestrator_extension_gets_search_contract(tmp_path: Path) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    RoleRegistry.register(
        "fixture-search-orchestrator",
        slots=SLOTS_PER_ROLE["decepticon"],
        llm_role_fallback="decepticon",
    )
    RoleRegistry.register(
        "fixture-search-specialist", slots=frozenset(), llm_role_fallback="decepticon"
    )
    try:
        assert len(get_search_middleware(role="fixture-search-orchestrator", backend=backend)) == 1
        assert get_search_middleware(role="fixture-search-specialist", backend=backend) == []
        assert get_search_middleware(role="soundwave", backend=backend) == []
    finally:
        RoleRegistry.unregister("fixture-search-orchestrator")
        RoleRegistry.unregister("fixture-search-specialist")


def test_document_import_error_preserves_one_result_per_tool_call() -> None:
    original = ToolMessage(content="Verifier returned evidence", tool_call_id="verify")
    other = ToolMessage(content="Parallel recon returned", tool_call_id="recon")
    messages = _document_error(
        [original, other], "verify", "Document publication pending; call publish_artifacts"
    )
    assert messages[0] is other
    own = [
        message
        for message in messages
        if isinstance(message, ToolMessage) and message.tool_call_id == "verify"
    ]
    assert len(own) == 1
    assert own[0].status == "error"
    assert "Verifier returned evidence" in own[0].text
    assert "publish_artifacts" in own[0].text


@pytest.mark.parametrize("asynchronous", [False, True])
def test_conversation_does_not_bootstrap_or_finalize_search(
    tmp_path: Path, asynchronous: bool
) -> None:
    import asyncio

    graph = create_agent(
        ToolModel(responses=[AIMessage(content="Hi! How can I help?")]),
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        checkpointer=InMemorySaver(),
    )
    config: RunnableConfig = {"configurable": {"thread_id": "conversation"}}
    assert "search_turn_active" not in graph.get_input_schema().model_fields
    payload: InputAgentState = {"messages": [HumanMessage(content="hi")]}
    result = (
        asyncio.run(graph.ainvoke(payload, config=config))
        if asynchronous
        else graph.invoke(payload, config=config)
    )
    assert len(result["messages"]) == 2
    assert result["messages"][-1].content == "Hi! How can I help?"
    assert result["search_turn_active"] is False
    session = SearchSession.model_validate_json(result["search_state"])
    assert session.final_attempts == 0 and session.disposition is None
    assert not result["search_receipt"]
    assert not list(tmp_path.rglob("opplan.json"))


def test_read_only_status_turn_preserves_an_unfinished_search(tmp_path: Path) -> None:
    @tool(description="Read the existing plan without changing it")
    def load_opplan() -> str:
        return "OBJ-01 remains pending"

    graph = create_agent(
        ToolModel(
            responses=[
                AIMessage(
                    content="", tool_calls=[{"id": "read-plan", "name": "load_opplan", "args": {}}]
                ),
                AIMessage(content="OBJ-01 is pending; the assessment is not complete."),
            ]
        ),
        tools=[load_opplan],
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        checkpointer=InMemorySaver(),
    )
    config: RunnableConfig = {"configurable": {"thread_id": "status-turn"}}
    session = SearchSession(
        thread_id="status-turn",
        run_id="pending",
        started_at="2026-10-25T00:00:00Z",
        final_attempts=3,
    )
    graph.update_state(
        config,
        {"search_state": session.model_dump_json(), "search_turn_active": True},
        as_node="tools",
    )
    result = graph.invoke(
        {"messages": [HumanMessage(content="What is the current status?")]}, config=config
    )
    assert result["messages"][-1].content == "OBJ-01 is pending; the assessment is not complete."
    assert result["search_state"] == session.model_dump_json()
    assert result["search_turn_active"] is False
    assert not result.get("search_receipt")
    assert not any(
        message.additional_kwargs.get("decepticon_internal") for message in result["messages"]
    )


def test_assessment_work_keeps_closure_guard_and_checkpoint_resume(tmp_path: Path) -> None:
    @tool(description="Synthetic assessment operation; never contacts a target")
    def execute() -> str:
        return "Synthetic experiment completed"

    graph = create_agent(
        ToolModel(
            responses=[
                AIMessage(
                    content="", tool_calls=[{"id": "experiment", "name": "execute", "args": {}}]
                ),
                *[AIMessage(content="Done without evidence") for _ in range(4)],
            ]
        ),
        tools=[execute],
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        checkpointer=InMemorySaver(),
        interrupt_after=["tools"],
    )
    config: RunnableConfig = {"configurable": {"thread_id": "assessment-turn"}}
    paused = graph.invoke(
        {"messages": [HumanMessage(content="Perform the synthetic assessment")]}, config=config
    )
    assert paused["search_turn_active"] is True
    with pytest.raises(SearchContractError, match="premature closure"):
        graph.invoke(None, config=config)
    state = graph.get_state(config).values
    assert state["search_turn_active"] is True
    assert not state["search_receipt"]
    directives = [m for m in state["messages"] if m.additional_kwargs.get("decepticon_internal")]
    assert len(directives) == 3


def test_autohunt_still_requires_a_receipt_before_any_work(tmp_path: Path) -> None:
    graph = create_agent(
        ToolModel(responses=[AIMessage(content="Finished without experiments")]),
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
    )
    with pytest.raises(SearchContractError, match="premature closure"):
        graph.invoke(
            {"messages": [HumanMessage(content="Assess the configured target")]},
            config={
                "configurable": {"target_type": "web_url", "target_value": "https://example.com"}
            },
        )


def test_conversation_preserves_terminal_receipt_until_new_assessment_work(tmp_path: Path) -> None:
    @tool(description="Synthetic assessment operation")
    def execute() -> str:
        return "New experiment"

    graph = create_agent(
        ToolModel(
            responses=[
                AIMessage(content="Hi!"),
                AIMessage(
                    content="", tool_calls=[{"id": "new-work", "name": "execute", "args": {}}]
                ),
                *[AIMessage(content="Done without a new receipt") for _ in range(4)],
            ]
        ),
        tools=[execute],
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        checkpointer=InMemorySaver(),
    )
    config: RunnableConfig = {"configurable": {"thread_id": "completed-search"}}
    terminal = SearchSession(
        thread_id="completed-search",
        run_id="finished",
        started_at="2026-10-25T00:00:00Z",
        status="terminal",
        disposition="budget_exhausted",
    )
    receipt = '{"run_id":"finished","disposition":"budget_exhausted"}'
    graph.update_state(
        config,
        {
            "search_state": terminal.model_dump_json(),
            "search_receipt": receipt,
            "search_turn_active": True,
        },
        as_node="tools",
    )
    conversation = graph.invoke({"messages": [HumanMessage(content="hi")]}, config=config)
    assert conversation["search_state"] == terminal.model_dump_json()
    assert conversation["search_receipt"] == receipt
    with pytest.raises(SearchContractError, match="premature closure"):
        graph.invoke(
            {"messages": [HumanMessage(content="Begin the next assessment")]}, config=config
        )
    next_search = graph.get_state(config).values
    assert SearchSession.model_validate_json(next_search["search_state"]).run_id != "finished"
    assert not next_search["search_receipt"]


def test_operator_question_and_answer_do_not_start_assessment_work(tmp_path: Path) -> None:
    @tool(description="Ask the operator for a choice; does not perform assessment work")
    def ask_user_question() -> str:
        return "No assessment requested"

    graph = create_agent(
        ToolModel(
            responses=[
                AIMessage(
                    content="",
                    tool_calls=[{"id": "question", "name": "ask_user_question", "args": {}}],
                ),
                AIMessage(content="Understood; no assessment has started."),
            ]
        ),
        tools=[ask_user_question],
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        checkpointer=InMemorySaver(),
        interrupt_after=["tools"],
    )
    config: RunnableConfig = {"configurable": {"thread_id": "operator-question"}}
    paused = graph.invoke(
        {"messages": [HumanMessage(content="Help me choose what to do next")]}, config=config
    )
    assert paused["search_turn_active"] is False
    result = graph.invoke(None, config=config)
    assert result["messages"][-1].content == "Understood; no assessment has started."
    assert not result["search_receipt"]
    assert not any(
        message.additional_kwargs.get("decepticon_internal") for message in result["messages"]
    )


def test_search_exhausted_rejects_self_asserted_independent_verification(
    tmp_path: Path,
) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    registry = ArtifactRegistry()
    hypothesis_draft = ArtifactDraft(
        kind=ArtifactKind.HYPOTHESIS,
        title="Check alternate path",
        slug="alternate-path",
        body="The alternate path claims verification without a verifier.",
        metadata={"status": "independently_verified"},
    )
    registry = create(registry, hypothesis_draft, "hypothesis")
    hypothesis = list_artifacts(registry)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=hypothesis.document_uuid,
            expected_revision=0,
            operation_key="hypothesis-initial",
            reason="Register candidate",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    registry = create(
        registry,
        ArtifactDraft(
            kind=ArtifactKind.ASSESSMENT_REPORT,
            title="Assessment",
            slug="security-assessment-report",
            body="## Conclusion\nNo verified goal; alternate path refuted.",
        ),
        "report",
    )
    report = list_artifacts(registry, ArtifactKind.ASSESSMENT_REPORT)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=report.document_uuid,
            expected_revision=0,
            operation_key="report-commit",
            reason="Record negative assessment",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    registry = persist_artifacts(registry, backend, "/workspace/engagement")
    resolved_draft = hypothesis_draft.model_copy(update={"metadata": {"status": "refuted"}})
    finalize_args = {
        "request": {
            "disposition": "search_exhausted",
            "report_document_uuid": str(report.document_uuid),
            "plan_revision": 0,
            "reason": "The reviewed alternative was refuted",
        }
    }
    responses = [
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "review",
                    "name": "review_search",
                    "args": {
                        "request": {
                            "plan_revision": 0,
                            "rationale": "The returned experiment refuted the only candidate path.",
                        }
                    },
                }
            ],
        ),
        AIMessage(
            content="",
            tool_calls=[{"id": "first-finalize", "name": "finalize_search", "args": finalize_args}],
        ),
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "edit-hypothesis",
                    "name": "edit_artifact",
                    "args": {
                        "update": {
                            "document_uuid": str(hypothesis.document_uuid),
                            "expected_draft_version": 1,
                            "draft": resolved_draft.model_dump(mode="json"),
                        }
                    },
                }
            ],
        ),
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "commit-hypothesis",
                    "name": "commit_artifact",
                    "args": {
                        "request": {
                            "document_uuid": str(hypothesis.document_uuid),
                            "expected_revision": 1,
                            "operation_key": "hypothesis-refuted",
                            "reason": "The experiment refuted the candidate",
                        }
                    },
                }
            ],
        ),
        AIMessage(
            content="",
            tool_calls=[{"id": "finalize", "name": "finalize_search", "args": finalize_args}],
        ),
        AIMessage(content="Search exhausted with the candidate refuted."),
    ]
    graph = create_agent(
        ToolModel(responses=responses),
        middleware=[SearchRuntimeMiddleware(backend)],
        state_schema=GoalState,
        checkpointer=InMemorySaver(),
    )
    config = {
        "recursion_limit": 80,
        "configurable": {
            "thread_id": "search-exhausted-thread",
            "search_policy_version": 2,
            "search_run_id": "run-1",
        },
    }
    session = SearchSession(
        thread_id="search-exhausted-thread",
        run_id="run-1",
        started_at="2026-12-15T00:00:00Z",
    )
    graph.update_state(
        config,
        {
            "artifact_registry": registry.model_dump_json(),
            "search_state": session.model_dump_json(),
            "search_task_events": {"run-1:experiment": "OBJ-01"},
            "workspace_path": "/workspace/engagement",
        },
        as_node="tools",
    )
    result = graph.invoke({"messages": [HumanMessage(content="Close the reviewed search")]}, config)
    rejection = next(
        message
        for message in result["messages"]
        if isinstance(message, ToolMessage) and message.tool_call_id == "first-finalize"
    )
    assert rejection.status == "error"
    assert str(hypothesis.document_uuid) in rejection.text
    assert "independently_verified" in rejection.text
    assert json.loads(result["search_receipt"])["disposition"] == "search_exhausted"
    resolved = ArtifactRegistry.model_validate_json(result["artifact_registry"])
    final_hypothesis = resolved.artifacts[str(hypothesis.document_uuid)]
    assert final_hypothesis.revisions[-1].draft.metadata["status"] == "refuted"


@pytest.mark.parametrize("use_async", [False, True])
@pytest.mark.asyncio
async def test_verifier_task_stamps_only_edits_made_after_dispatch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, use_async: bool
) -> None:
    registry, scoped = candidate(tmp_path)
    hypothesis = ArtifactDraft(
        kind=ArtifactKind.HYPOTHESIS,
        title="Alternate path",
        slug="alternate-path",
        body="A specific cross-tenant read path.",
        metadata={"status": "open"},
    )
    registry = create(registry, hypothesis, "hypothesis")
    item = list_artifacts(registry, ArtifactKind.HYPOTHESIS)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=item.document_uuid,
            expected_revision=0,
            operation_key="candidate-commit",
            reason="candidate",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    item = list_artifacts(registry, ArtifactKind.HYPOTHESIS)[0]
    finding = list_artifacts(registry, ArtifactKind.FINDING)[0]
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    registry = persist_artifacts(registry, backend, "/workspace/engagement")
    middleware = SearchRuntimeMiddleware(backend)
    monkeypatch.setattr(middleware, "_enabled", lambda _state: True)
    monkeypatch.setattr(
        runtime_module,
        "get_config",
        lambda: {"configurable": {"research_scope_digest": SCOPE}},
    )
    args = {"subagent_type": "finding_verifier", "description": finding.current_path}
    call = {"id": "verifier-task", "name": "task", "args": args}
    request = SimpleNamespace(
        tool_call=call,
        state={
            "messages": [AIMessage(content="", tool_calls=[call])],
            "search_state": SearchSession(
                thread_id="verified", run_id="run", started_at="2026-12-15T00:00:00Z"
            ).model_dump_json(),
            "artifact_registry": registry.model_dump_json(),
            "workspace_path": "/workspace/engagement",
        },
    )

    def handler(_request: object) -> ToolMessage:
        path = "/workspace/" + finding.current_path
        scoped.edit(
            path, '"verification_status": "unverified"', '"verification_status": "verified"'
        )
        scoped.edit(
            path,
            '"verification_rationale": "pending"',
            '"verification_rationale": "Reproduced candidate with matched control"',
        )
        reference = {
            "document_uuid": str(item.document_uuid),
            "revision": item.revision,
            "content_hash": item.content_hash,
        }
        scoped.edit(
            path,
            '"result_kind": "vulnerability"',
            '"candidate_verification": '
            + json.dumps(reference)
            + '\n"result_kind": "vulnerability"',
        )
        return ToolMessage(content="Verifier returned", tool_call_id="verifier-task")

    async def async_handler(_request: object) -> ToolMessage:
        return handler(_request)

    result = (
        await middleware.awrap_tool_call(request, async_handler)
        if use_async
        else middleware.wrap_tool_call(request, handler)
    )
    assert isinstance(result, Command)
    assert result.update is not None
    imported = ArtifactRegistry.model_validate_json(result.update["artifact_registry"])
    assert (
        "__decepticon_candidate_attestation"
        in list_artifacts(imported, ArtifactKind.FINDING)[0].revisions[-1].draft.metadata
    )


@pytest.mark.parametrize("reporter_edit", [False, True])
def test_search_exhausted_accepts_verifier_attested_candidate(
    tmp_path: Path, reporter_edit: bool
) -> None:
    registry, scoped = candidate(tmp_path)
    hypothesis = ArtifactDraft(
        kind=ArtifactKind.HYPOTHESIS,
        title="Alternate path",
        slug="alternate-path",
        body="A specific cross-tenant read path.",
        metadata={"status": "open"},
    )
    registry = create(registry, hypothesis, "hypothesis")
    item = list_artifacts(registry, ArtifactKind.HYPOTHESIS)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=item.document_uuid,
            expected_revision=0,
            operation_key="hypothesis-commit",
            reason="candidate",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    item = list_artifacts(registry, ArtifactKind.HYPOTHESIS)[0]
    finding = list_artifacts(registry, ArtifactKind.FINDING)[0]
    baselines = candidate_handoff_baselines(registry, scoped, finding.current_path)
    reference = {
        "document_uuid": str(item.document_uuid),
        "revision": item.revision,
        "content_hash": item.content_hash,
    }
    scoped.edit(
        "/workspace/" + finding.current_path,
        '"verification_status": "unverified"',
        '"verification_status": "verified"',
    )
    scoped.edit(
        "/workspace/" + finding.current_path,
        '"verification_rationale": "pending"',
        '"verification_rationale": "Reproduced candidate and matched control"',
    )
    scoped.edit(
        "/workspace/" + finding.current_path,
        '"result_kind": "vulnerability"',
        '"candidate_verification": ' + json.dumps(reference) + '\n"result_kind": "vulnerability"',
    )
    registry = import_specialist_edits(
        registry,
        scoped,
        SpecialistHandoff(
            context=ActorContext(actor="run:verifier-task", role="finding_verifier"),
            assignment=finding.current_path,
            scope_digest=SCOPE,
            baseline_hashes=baselines,
        ),
    )
    item = list_artifacts(registry, ArtifactKind.HYPOTHESIS)[0]
    registry = update_draft(
        registry,
        DraftUpdate(
            document_uuid=item.document_uuid,
            expected_draft_version=item.draft_version,
            draft=hypothesis.model_copy(update={"metadata": {"status": "independently_verified"}}),
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=item.document_uuid,
            expected_revision=1,
            operation_key="hypothesis-status",
            reason="independent verifier confirmed claim",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    if reporter_edit:
        finding = list_artifacts(registry, ArtifactKind.FINDING)[0]
        reporter = ActorContext(actor="run:reporter-task", role="finding_reporter")
        registry = update_draft(
            registry,
            DraftUpdate(
                document_uuid=finding.document_uuid,
                expected_draft_version=finding.draft_version,
                draft=finding.draft.model_copy(
                    update={"metadata": {**finding.draft.metadata, "reporter_note": "Copy edit"}}
                ),
            ),
            reporter,
        )
        registry = commit(
            registry,
            CommitRequest(
                document_uuid=finding.document_uuid,
                expected_revision=finding.revision,
                operation_key="reporter-edit",
                reason="Report copy edit",
            ),
            reporter,
        )
    registry = create(
        registry,
        ArtifactDraft(
            kind=ArtifactKind.ASSESSMENT_REPORT,
            title="Assessment",
            slug="security-assessment-report",
            body="## Conclusion\nVerified alternate path.",
        ),
        "report",
    )
    report = list_artifacts(registry, ArtifactKind.ASSESSMENT_REPORT)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=report.document_uuid,
            expected_revision=0,
            operation_key="report-commit",
            reason="assessment",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    registry = persist_artifacts(registry, backend, "/workspace/engagement")
    responses = [
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "review",
                    "name": "review_search",
                    "args": {
                        "request": {
                            "plan_revision": 0,
                            "rationale": "Verifier confirmed the alternate path.",
                        }
                    },
                }
            ],
        ),
        AIMessage(
            content="",
            tool_calls=[
                {
                    "id": "finalize",
                    "name": "finalize_search",
                    "args": {
                        "request": {
                            "disposition": "search_exhausted",
                            "report_document_uuid": str(report.document_uuid),
                            "plan_revision": 0,
                            "reason": "All registered paths were reviewed.",
                        }
                    },
                }
            ],
        ),
        AIMessage(content="Reviewed search closed."),
    ]
    graph = create_agent(
        ToolModel(responses=responses),
        middleware=[SearchRuntimeMiddleware(backend)],
        state_schema=GoalState,
        checkpointer=InMemorySaver(),
    )
    config = {
        "recursion_limit": 40,
        "configurable": {
            "thread_id": "attested-candidate",
            "search_policy_version": 2,
            "search_run_id": "run",
            "research_scope_digest": SCOPE,
        },
    }
    graph.update_state(
        config,
        {
            "artifact_registry": registry.model_dump_json(),
            "search_state": SearchSession(
                thread_id="attested-candidate", run_id="run", started_at="2026-12-15T00:00:00Z"
            ).model_dump_json(),
            "search_task_events": {"run:experiment": "OBJ-01"},
            "workspace_path": "/workspace/engagement",
        },
        as_node="tools",
    )
    result = graph.invoke({"messages": [HumanMessage(content="Close reviewed search")]}, config)
    assert json.loads(result["search_receipt"])["disposition"] == "search_exhausted"


def test_finalize_search_goal_met_reports_specific_failed_condition(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    report_draft = ArtifactDraft(
        kind=ArtifactKind.ASSESSMENT_REPORT,
        title="Assessment Report",
        slug="assessment-report",
        body="## Summary\nReport.",
    )
    registry = create(ArtifactRegistry(), report_draft, "create-report")
    report = list_artifacts(registry, ArtifactKind.ASSESSMENT_REPORT)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=report.document_uuid,
            expected_revision=0,
            operation_key="commit-report",
            reason="final report",
        ),
        ActorContext(actor="parent", role="decepticon"),
    )
    registry = persist_artifacts(registry, backend, "/workspace/engagement")
    session = SearchSession(
        thread_id="thread-1",
        run_id="run-1",
        started_at="2026-12-22T00:00:00Z",
        reviewed_plan_revision=1,
        reviewed_task_ids=("run-1:experiment",),
    )
    runtime = SimpleNamespace(
        state={
            "artifact_registry": registry.model_dump_json(),
            "search_state": session.model_dump_json(),
            "search_task_events": {"run-1:experiment": "OBJ-01"},
            "workspace_path": "/workspace/engagement",
            "objectives": [
                {
                    "id": "OBJ-01",
                    "phase": "recon",
                    "title": "Recon",
                    "description": "Recon",
                    "acceptance_criteria": ["done"],
                    "priority": 1,
                    "status": "completed",
                }
            ],
            "plan_revision": 1,
        },
        tool_call_id="finalize-goal-met",
    )
    monkeypatch.setattr(search_tools_module, "get_config", lambda: {})
    finalize = next(tool for tool in build_search_tools(backend) if tool.name == "finalize_search")
    assert finalize.func is not None
    result = finalize.func(
        FinalizeSearchRequest(
            disposition="goal_met",
            report_document_uuid=report.document_uuid,
            plan_revision=1,
            reason="Verified finding ready",
        ),
        runtime,
    )
    assert result.update is not None
    msg = result.update["messages"][0].content
    assert "no qualifying verified High/Critical finding" in msg


def test_operator_stop_closes_search_with_terminal_receipt(tmp_path: Path) -> None:
    """An operator runtime stop writes an operator_stopped terminal receipt and
    ends the run, without the agent satisfying the finalize contract and without
    the premature-closure directive loop."""
    model = ToolModel(responses=[AIMessage(content="still working")])
    graph = create_agent(
        model,
        middleware=[
            SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
        ],
        checkpointer=InMemorySaver(),
    )
    config = {
        "configurable": {
            "thread_id": "op-stop-thread",
            "search_policy_version": 2,
            "search_run_id": "run-op",
            "search_operator_stop": True,
            "search_operator_stop_reason": "Operator ended: assessment complete",
        }
    }
    graph.invoke(
        {"messages": [HumanMessage(content="Find a verified High vulnerability")]},
        config=config,
    )
    values = graph.get_state(config).values
    receipt = SearchReceipt.model_validate_json(values["search_receipt"])
    assert receipt.disposition == "operator_stopped"
    assert "assessment complete" in receipt.reason
    assert receipt.run_id == "run-op"
    directives = [
        message
        for message in values["messages"]
        if isinstance(message, HumanMessage)
        and str(message.content).startswith("The search has no validated terminal receipt.")
    ]
    assert directives == []


def test_operator_stop_on_terminal_session_ends_without_rewriting_receipt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """With the flag set and the search already terminal, the run ends at the
    model boundary (no further tool runs) and the standing receipt is kept."""
    monkeypatch.setattr(
        runtime_module,
        "get_config",
        lambda: {"configurable": {"search_policy_version": 2, "search_operator_stop": True}},
    )
    middleware = SearchRuntimeMiddleware(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    terminal = SearchSession(
        thread_id="t",
        run_id="r",
        started_at="2026-01-01T00:00:00Z",
        status="terminal",
        disposition="goal_met",
        reason="verified high delivered",
    )
    state: SearchRuntimeState = {
        "search_state": terminal.model_dump_json(),
        "search_receipt": "prior-receipt",
    }
    result = middleware.before_model(state, SimpleNamespace())
    assert result == {"jump_to": "end"}
