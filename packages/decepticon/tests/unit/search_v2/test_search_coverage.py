"""Coverage entries: checked when written, disclosed when a search closes."""

from pathlib import Path
from types import SimpleNamespace
from typing import Literal
from uuid import UUID

import pytest
from deepagents.backends import FilesystemBackend
from pydantic import JsonValue

from decepticon.artifacts import (
    ActorContext,
    ArtifactDraft,
    ArtifactKind,
    ArtifactLink,
    ArtifactRegistry,
    CommitRequest,
    DraftUpdate,
    commit,
    create,
    get_artifact,
    list_artifacts,
    update_draft,
)
from decepticon.middleware import search_tools as search_tools_module
from decepticon.middleware.artifact_tools import build_artifact_tools, persist_artifacts
from decepticon.middleware.search_coverage import check_coverage_metadata, check_open_coverage
from decepticon.middleware.search_policy import SearchContractError, SearchSession
from decepticon.middleware.search_tools import FinalizeSearchRequest, build_search_tools

from .test_search_evidence import SCOPE, candidate, verify

ACTOR = ActorContext(actor="decepticon", role="decepticon")


def info(coverage: JsonValue, body: str = "No test account.", slug: str = "entry") -> ArtifactDraft:
    return ArtifactDraft(
        kind=ArtifactKind.INFO_ENTRY,
        title="Admin authorization",
        slug=slug,
        body=body,
        metadata={"coverage": coverage},
    )


def covered(outcome: JsonValue) -> JsonValue:
    return {"surface": "/admin", "risk_area": "authz", "outcome": outcome}


def add(registry: ArtifactRegistry, draft: ArtifactDraft) -> tuple[ArtifactRegistry, UUID]:
    registry = create(registry, draft, draft.slug)
    uuid = list(registry.artifacts.values())[-1].document_uuid
    return save(registry, uuid), uuid


def save(registry: ArtifactRegistry, uuid: UUID) -> ArtifactRegistry:
    item = get_artifact(registry, uuid)
    request = CommitRequest(
        document_uuid=uuid,
        expected_revision=item.revision,
        operation_key=f"{uuid}-{item.revision}",
        reason="Record",
    )
    return commit(registry, request, ACTOR)


def edit(registry: ArtifactRegistry, uuid: UUID, **changes: object) -> ArtifactRegistry:
    item = get_artifact(registry, uuid)
    update = DraftUpdate(
        document_uuid=uuid,
        expected_draft_version=item.draft_version,
        draft=item.draft.model_copy(update=changes),
    )
    return update_draft(registry, update, ACTOR)


def link(registry: ArtifactRegistry, report: UUID, *targets: UUID) -> ArtifactRegistry:
    links = tuple(
        ArtifactLink(
            relation="reports",
            document_uuid=uuid,
            revision=get_artifact(registry, uuid).revision,
            content_hash=get_artifact(registry, uuid).content_hash,
        )
        for uuid in targets
    )
    return save(edit(registry, report, links=links), report)


def test_valid_coverage_is_accepted() -> None:
    check_coverage_metadata(info(covered("no_issue_found"), body=""))
    check_coverage_metadata(info(covered("needs_follow_up")))
    check_coverage_metadata(info({}).model_copy(update={"metadata": {}}))
    finding = info("free text").model_copy(update={"kind": ArtifactKind.ATTACK_PLAN})
    check_coverage_metadata(finding)


@pytest.mark.parametrize(
    "coverage",
    [
        "blocked",
        None,
        {"surface": "/admin", "outcome": "reported"},
        {"surface": " ", "risk_area": "authz", "outcome": "reported"},
        covered("untested"),
        covered(["reported"]),
    ],
)
def test_malformed_coverage_is_rejected(coverage: JsonValue) -> None:
    with pytest.raises(SearchContractError, match="metadata.coverage on an info_entry"):
        check_coverage_metadata(info(coverage))


@pytest.mark.parametrize("outcome", ["ruled_out", "not_applicable", "needs_follow_up"])
def test_outcome_without_a_reason_is_rejected(outcome: str) -> None:
    with pytest.raises(SearchContractError, match=f"{outcome} needs its evidence or reason"):
        check_coverage_metadata(info(covered(outcome), body="  "))


def test_create_and_edit_tools_reject_malformed_coverage(tmp_path: Path) -> None:
    tools = {
        tool.name: tool.func
        for tool in build_artifact_tools(FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    }
    registry, uuid = add(ArtifactRegistry(), info(covered("needs_follow_up")))
    runtime = SimpleNamespace(
        state={"artifact_registry": registry.model_dump_json()}, tool_call_id="call"
    )
    created = tools["create_artifact"](info("blocked", slug="other"), "other", runtime)
    edited = tools["edit_artifact"](
        DraftUpdate(document_uuid=uuid, expected_draft_version=1, draft=info(covered("done"))),
        runtime,
    )
    for result in (created, edited):
        assert set(result.update) == {"messages"}
        message = result.update["messages"][0]
        assert message.status == "error"
        assert "metadata.coverage on an info_entry" in message.text


def test_open_coverage_list_is_bounded() -> None:
    registry = ArtifactRegistry()
    for index in range(14):
        registry, _ = add(registry, info(covered("needs_follow_up"), slug=f"surface-{index}"))
    with pytest.raises(SearchContractError) as caught:
        check_open_coverage(registry, set())
    error = str(caught.value)
    assert "omits 14 coverage" in error
    assert "INFO-12 " in error
    assert "INFO-13 " not in error
    assert "; 2 more: inspect_artifacts to list them" in error


def close_search(
    registry: ArtifactRegistry,
    report: UUID,
    backend: FilesystemBackend,
    disposition: Literal["goal_met", "search_exhausted"],
) -> str:
    """Finalize and return the tool error, or "closed"."""
    session = SearchSession(
        thread_id="thread",
        run_id="run",
        started_at="2026-10-18T00:00:00Z",
        reviewed_task_ids=("run:experiment",),
    )
    published = persist_artifacts(registry, backend, "/workspace/engagement")
    runtime = SimpleNamespace(
        state={
            "artifact_registry": published.model_dump_json(),
            "search_state": session.model_dump_json(),
            "search_task_events": {"run:experiment": "OBJ-01"},
            "workspace_path": "/workspace/engagement",
            "objectives": [{"id": "OBJ-01", "status": "completed"}],
            "plan_revision": 0,
        },
        tool_call_id="finalize",
    )
    request = FinalizeSearchRequest(
        disposition=disposition,
        report_document_uuid=report,
        plan_revision=0,
        reason="All candidate paths reviewed",
    )
    finalize = next(tool for tool in build_search_tools(backend) if tool.name == "finalize_search")
    message = finalize.func(request, runtime).update["messages"][0]
    return message.text if message.status == "error" else "closed"


def add_report(registry: ArtifactRegistry) -> tuple[ArtifactRegistry, UUID]:
    return add(
        registry,
        ArtifactDraft(
            kind=ArtifactKind.ASSESSMENT_REPORT,
            title="Assessment",
            slug="security-assessment-report",
            body="Assessment result.",
        ),
    )


def test_exhausted_search_must_report_open_coverage(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    monkeypatch.setattr(search_tools_module, "get_config", lambda: {})
    registry, _ = add(
        ArtifactRegistry(),
        ArtifactDraft(
            kind=ArtifactKind.HYPOTHESIS,
            title="Path",
            slug="path",
            body="Refuted.",
            metadata={"status": "refuted"},
        ),
    )
    registry, report = add_report(registry)
    registry, open_entry = add(registry, info(covered("needs_follow_up")))

    def close(current: ArtifactRegistry) -> str:
        return close_search(current, report, backend, "search_exhausted")

    unlinked = close(registry)
    assert unlinked == (
        "The assessment report omits 1 coverage entry(ies) that need follow-up: "
        f"INFO-01 {open_entry} (latest revision not linked). Finish the test and update the "
        "entry, or link its latest committed revision from the report. Commit the changes, "
        "then retry finalize_search."
    )
    linked = link(registry, report, open_entry)
    disclosed = close(linked)
    assert disclosed == "closed"

    still_open = save(edit(linked, open_entry, body="Account locked."), open_entry)
    stale_link = close(still_open)
    assert f"{open_entry} (latest revision not linked)" in stale_link

    resolved = edit(still_open, open_entry, metadata={"coverage": covered("no_issue_found")})
    uncommitted = close(resolved)
    assert f"{open_entry} (uncommitted)" in uncommitted
    finished = close(save(resolved, open_entry))
    assert finished == "closed"


def test_goal_met_must_report_open_coverage(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry, scoped = candidate(tmp_path)
    registry = verify(registry, scoped)
    finding = list_artifacts(registry)[0].document_uuid
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    monkeypatch.setattr(
        search_tools_module,
        "get_config",
        lambda: {"configurable": {"research_scope_digest": SCOPE}},
    )
    registry, report = add_report(registry)
    registry, open_entry = add(registry, info(covered("needs_follow_up")))

    finding_only = link(registry, report, finding)
    omitted = close_search(finding_only, report, backend, "goal_met")
    assert str(open_entry) in omitted
    both = link(finding_only, report, finding, open_entry)
    disclosed = close_search(both, report, backend, "goal_met")
    assert disclosed == "closed"


def test_registry_saved_with_free_form_coverage_still_loads_and_closes() -> None:
    registry, _ = add(ArtifactRegistry(), info("blocked"))
    loaded = ArtifactRegistry.model_validate_json(registry.model_dump_json())
    check_open_coverage(loaded, set())
