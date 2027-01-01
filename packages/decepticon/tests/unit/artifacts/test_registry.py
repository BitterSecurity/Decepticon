from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from pathlib import Path
from threading import Barrier
from types import SimpleNamespace
from typing import cast
from uuid import uuid4

import pytest
from deepagents.backends import FilesystemBackend
from langchain.tools import ToolRuntime
from pydantic import ValidationError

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
    get_artifact,
    list_artifacts,
    materialize,
    update_draft,
)
from decepticon.middleware.artifact_backend import ArtifactFilesystemBackend
from decepticon.middleware.artifact_tools import publish_artifact

ACTOR = ActorContext(actor="parent", role="orchestrator")


def draft() -> ArtifactDraft:
    return ArtifactDraft(
        kind=ArtifactKind.FINDING,
        title="테넌트 문서 읽기",
        slug="cross-tenant-document-read",
        severity="high",
        body="# Finding",
        metadata={
            "cvss_score": 8.1,
            "verification_status": "verified",
            "evidence": ["evidence/response.http"],
        },
    )


def initial() -> ArtifactRegistry:
    return create(ArtifactRegistry(), draft(), "create")


def committed(registry: ArtifactRegistry) -> ArtifactRegistry:
    artifact = list_artifacts(registry)[0]
    return commit(
        registry,
        CommitRequest(
            document_uuid=artifact.document_uuid,
            expected_revision=artifact.revision,
            operation_key=f"commit-{artifact.revision}",
            reason="handoff",
        ),
        ACTOR,
    )


@pytest.mark.parametrize(
    ("max_bytes", "content", "error"),
    [(3, None, "file_too_large"), (4, b"safe", None), (5, b"safe", None)],
)
def test_artifact_download_enforces_byte_limit(
    tmp_path: Path, max_bytes: int, content: bytes | None, error: str | None
) -> None:
    files = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    write = files.write("/workspace/artifact-bounds/findings/finding.md", "safe")
    assert write.error is None
    backend = ArtifactFilesystemBackend(files, "/workspace/artifact-bounds")

    [response] = backend.download_files(["findings/finding.md"], max_bytes=max_bytes)

    assert response.content == content
    assert response.error == error


@pytest.mark.parametrize("max_bytes", [0, -1])
def test_artifact_download_rejects_nonpositive_byte_limit(tmp_path: Path, max_bytes: int) -> None:
    backend = ArtifactFilesystemBackend(
        FilesystemBackend(root_dir=tmp_path, virtual_mode=True), "/workspace/artifact-bounds"
    )
    with pytest.raises(ValueError, match="max_bytes must be positive"):
        backend.download_files(["findings/finding.md"], max_bytes=max_bytes)


def test_multiple_draft_edits_make_one_snapshot_when_committed(tmp_path: Path) -> None:
    # Given a stable identity edited repeatedly without a commit.
    registry = initial()
    identity = list_artifacts(registry)[0].document_uuid
    for number in range(5):
        artifact = get_artifact(registry, identity)
        registry = update_draft(
            registry,
            DraftUpdate(
                document_uuid=identity,
                expected_draft_version=artifact.draft_version,
                draft=artifact.draft.model_copy(update={"body": f"revision body {number}"}),
            ),
            ACTOR,
        )
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    # When one semantic milestone is committed and materialized.
    result = materialize(committed(registry), backend)
    # Then only one permanent snapshot exists and the rich Markdown is published.
    artifact = get_artifact(result, identity)
    assert artifact.revision == 1
    assert artifact.draft_version == 6
    assert len(list(tmp_path.glob("plan/artifacts/*/*.json"))) == 1
    content = (tmp_path / artifact.current_path).read_text()
    assert "테넌트 문서 읽기" in content and '"cvss_score": 8.1' in content
    assert artifact.current_path == "findings/high_01_cross-tenant-document-read.md"
    assert sha256(content.encode()).hexdigest() == artifact.revisions[-1].markdown_sha256
    assert (
        ArtifactRegistry.model_validate_json((tmp_path / "plan/artifact-registry.json").read_text())
        == result
    )


def test_noop_and_idempotent_commit_when_retried() -> None:
    # Given an already committed request.
    registry = committed(initial())
    artifact = list_artifacts(registry)[0]
    # When the original commit and then unchanged content are committed.
    retry = commit(
        registry,
        CommitRequest(
            document_uuid=artifact.document_uuid,
            expected_revision=0,
            operation_key="commit-0",
            reason="handoff",
        ),
        ACTOR,
    )
    result = committed(retry)
    # Then no extra semantic revisions or UUIDs are allocated.
    assert list_artifacts(result)[0].revision == 1
    assert create(result, draft(), "create") == result
    with pytest.raises(ArtifactError, match="different input"):
        create(result, draft().model_copy(update={"body": "different"}), "create")


def test_stale_requests_are_rejected_when_revision_advanced() -> None:
    # Given an existing committed artifact.
    registry = committed(initial())
    artifact = list_artifacts(registry)[0]
    # When outdated revision or draft counters are submitted.
    with pytest.raises(ArtifactError, match="Stale committed"):
        commit(
            registry,
            CommitRequest(
                document_uuid=artifact.document_uuid,
                expected_revision=0,
                operation_key="stale",
                reason="handoff",
            ),
            ACTOR,
        )
    with pytest.raises(ArtifactError, match="Stale draft"):
        update_draft(
            registry,
            DraftUpdate(
                document_uuid=artifact.document_uuid, expected_draft_version=2, draft=draft()
            ),
            ACTOR,
        )
    # Then the original remains unchanged.
    assert list_artifacts(registry)[0].revision == 1


def test_rename_preserves_prior_snapshot_when_new_revision_committed(tmp_path: Path) -> None:
    # Given one published snapshot.
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    registry = materialize(committed(initial()), backend)
    artifact = list_artifacts(registry)[0]
    snapshot = tmp_path / f"plan/artifacts/{artifact.document_uuid}/000001.json"
    original = snapshot.read_bytes()
    changed = artifact.draft.model_copy(
        update={"severity": "medium", "slug": "tenant-document-disclosure"}
    )
    registry = update_draft(
        registry,
        DraftUpdate(document_uuid=artifact.document_uuid, expected_draft_version=1, draft=changed),
        ACTOR,
    )
    # When renamed and committed.
    result = materialize(committed(registry), backend)
    # Then identity/history remain stable and old view is an alias.
    current = list_artifacts(result)[0]
    assert current.document_uuid == artifact.document_uuid
    assert current.revision == 2 and current.label == "FIND-01"
    assert snapshot.read_bytes() == original
    assert current.revisions[-1].previous_hash == artifact.content_hash
    assert (
        tmp_path / artifact.current_path
    ).read_text() == "Moved to [FIND-01](medium_01_tenant-document-disclosure.md).\n"


def test_uuid_links_validate_when_pinned() -> None:
    # Given a committed reference target.
    registry = committed(initial())
    target = list_artifacts(registry)[0]
    link = ArtifactLink(
        relation="supports",
        document_uuid=target.document_uuid,
        revision=1,
        content_hash=target.content_hash,
    )
    hypothesis = ArtifactDraft(
        kind=ArtifactKind.HYPOTHESIS,
        title="Tenant boundary",
        slug="tenant-boundary-check",
        body="Evidence",
        links=(link,),
    )
    # When linking by immutable revision/hash.
    result = create(registry, hypothesis, "hypothesis")
    # Then the system allocates a separate UUID and rejects dangling/corrupt links.
    assert (
        list_artifacts(result)[1].current_path == "plan/hypotheses/HYP_01_tenant-boundary-check.md"
    )
    assert list_artifacts(result)[1].document_uuid != target.document_uuid
    for bad_link in (
        link.model_copy(update={"document_uuid": uuid4()}),
        link.model_copy(update={"content_hash": "0" * 64}),
    ):
        with pytest.raises(ArtifactError):
            create(registry, hypothesis.model_copy(update={"links": (bad_link,)}), "bad")


@pytest.mark.parametrize("slug", ["../escape", "bad/name", "UPPER-case", "bad--slug", "a" * 81])
def test_malformed_slug_rejected_when_parsed(slug: str) -> None:
    # Given an untrusted filename slug.
    payload = draft().model_dump()
    payload["slug"] = slug
    # When parsing, then path traversal and malformed names fail.
    with pytest.raises(ValidationError):
        ArtifactDraft.model_validate(payload)


def test_reporter_preserves_verdict_when_updating_content() -> None:
    # Given an independent verification verdict.
    registry = committed(initial())
    artifact = list_artifacts(registry)[0]
    replacement = draft().model_copy(
        update={"body": "Report presentation", "metadata": {"verification_status": "unverified"}}
    )
    reporter = ActorContext(actor="report", role="finding_reporter")
    # When the reporter updates the document.
    result = update_draft(
        registry,
        DraftUpdate(
            document_uuid=artifact.document_uuid, expected_draft_version=1, draft=replacement
        ),
        reporter,
    )
    # Then the independent verdict remains intact.
    assert list_artifacts(result)[0].draft.metadata["verification_status"] == "verified"


def test_info_entries_share_one_view_when_materialized(tmp_path: Path) -> None:
    # Given two structured info entries with distinct identities.
    registry = ArtifactRegistry()
    for number in range(2):
        entry = ArtifactDraft(
            kind=ArtifactKind.INFO_ENTRY,
            title=f"Control {number}",
            slug=f"control-result-{number}",
            body="Blocked",
            metadata={"kind": "negative_result", "target": "tenant"},
        )
        registry = create(registry, entry, f"info-{number}")
        artifact = list_artifacts(registry)[-1]
        registry = commit(
            registry,
            CommitRequest(
                document_uuid=artifact.document_uuid,
                expected_revision=0,
                operation_key=f"info-commit-{number}",
                reason="result",
            ),
            ACTOR,
        )
    # When materialized.
    materialize(registry, FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    # Then one log retains structured entries and stable labels.
    files = list((tmp_path / "findings").glob("*.md"))
    assert len(files) == 1
    assert "INFO-01" in files[0].read_text() and "INFO-02" in files[0].read_text()


def test_report_may_pin_an_earlier_immutable_information_log(tmp_path: Path) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    entry = ArtifactDraft(
        kind=ArtifactKind.INFO_ENTRY,
        title="Control",
        slug="control-result",
        body="First observation",
        metadata={"kind": "negative_result"},
    )
    registry = create(ArtifactRegistry(), entry, "first-info")
    info = list_artifacts(registry)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=info.document_uuid,
            expected_revision=0,
            operation_key="first-info-commit",
            reason="observed",
        ),
        ACTOR,
    )
    registry = materialize(registry, backend)
    first = registry.information_log
    assert first is not None
    registry = update_draft(
        registry,
        DraftUpdate(
            document_uuid=info.document_uuid,
            expected_draft_version=1,
            draft=entry.model_copy(update={"body": "Second observation"}),
        ),
        ACTOR,
    )
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=info.document_uuid,
            expected_revision=1,
            operation_key="second-info-commit",
            reason="follow-up",
        ),
        ACTOR,
    )
    registry = ArtifactRegistry.model_validate_json(
        materialize(registry, backend).model_dump_json()
    )
    assert registry.information_log is not None
    assert registry.information_log.revision > first.revision
    pinned = ArtifactLink(
        relation="reports",
        document_uuid=registry.information_log_uuid,
        revision=first.revision,
        content_hash=first.markdown_sha256,
    )
    report = ArtifactDraft(
        kind=ArtifactKind.ASSESSMENT_REPORT,
        title="Assessment",
        slug="security-assessment-report",
        body="Earlier observation remains cited",
        links=(pinned,),
    )
    assert create(registry, report, "report").artifacts
    with pytest.raises(ArtifactError, match="Pinned information log"):
        create(
            registry,
            report.model_copy(
                update={"links": (pinned.model_copy(update={"content_hash": "0" * 64}),)}
            ),
            "bad-report",
        )


def test_failed_materialization_is_retryable_when_view_parent_is_file(tmp_path: Path) -> None:
    # Given a filesystem obstruction after immutable snapshots can be written.
    registry = committed(initial())
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    obstruction = tmp_path / "findings"
    obstruction.write_text("obstruction")
    # When publication fails then the checkpoint stays unpublished.
    with pytest.raises((MaterializationError, FileExistsError, NotADirectoryError)):
        materialize(registry, backend)
    assert not registry.materialized
    assert not (tmp_path / "plan/artifact-registry.json").exists()
    obstruction.unlink()
    assert materialize(registry, backend).materialized


def test_backend_exception_is_retryable_materialization_error(tmp_path: Path) -> None:
    class FailingBackend(FilesystemBackend):
        def upload_files(self, files):
            raise OSError("fixture upload unavailable")

    registry = committed(initial())
    with pytest.raises(MaterializationError, match="fixture upload unavailable"):
        materialize(registry, FailingBackend(root_dir=tmp_path, virtual_mode=True))
    assert not registry.materialized


def test_tool_checkpoint_keeps_identity_after_backend_failure(tmp_path: Path) -> None:
    class FailingOnceBackend(FilesystemBackend):
        fail_next_upload = True

        def upload_files(self, files):
            if self.fail_next_upload:
                self.fail_next_upload = False
                raise OSError("fixture publication interrupted")
            return super().upload_files(files)

    backend = FailingOnceBackend(root_dir=tmp_path, virtual_mode=True)
    registry = committed(initial())
    runtime = cast(
        ToolRuntime,
        SimpleNamespace(
            state={"workspace_path": "/workspace/engagement"},
            tool_call_id="publish",
        ),
    )
    pending = publish_artifact(registry, runtime, backend)
    assert pending.update is not None
    saved = ArtifactRegistry.model_validate_json(pending.update["artifact_registry"])
    assert not saved.materialized
    assert saved.operations == registry.operations
    assert list_artifacts(saved)[0].document_uuid == list_artifacts(registry)[0].document_uuid
    completed = publish_artifact(saved, runtime, backend)
    assert completed.update is not None
    published = ArtifactRegistry.model_validate_json(completed.update["artifact_registry"])
    assert published.materialized, completed.update["messages"]
    assert list_artifacts(published)[0].document_uuid == list_artifacts(registry)[0].document_uuid


def test_partial_snapshot_retry_recovers_after_interrupted_write(tmp_path: Path) -> None:
    registry = committed(initial())
    artifact = list_artifacts(registry)[0]
    snapshot = tmp_path / f"plan/artifacts/{artifact.document_uuid}/000001.json"
    snapshot.parent.mkdir(parents=True)
    snapshot.write_bytes(b'{\n  "sc')
    published = materialize(registry, FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    assert published.materialized
    expected = artifact.revisions[0].model_dump_json(indent=2).encode()
    assert snapshot.read_bytes() == expected


def test_empty_registry_retry_recovers_after_interrupted_write(tmp_path: Path) -> None:
    registry = committed(initial())
    path = tmp_path / "plan/artifact-registry.json"
    path.parent.mkdir()
    path.write_bytes(b"")
    published = materialize(registry, FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    assert published.materialized
    assert path.read_bytes()


def _independent_finding(title: str, slug: str, key: str) -> ArtifactRegistry:
    created = create(
        ArtifactRegistry(),
        draft().model_copy(update={"title": title, "slug": slug}),
        f"create-{key}",
    )
    return committed(created)


def test_empty_registry_cannot_hide_a_prior_committed_document(tmp_path: Path) -> None:
    first = _independent_finding("스레드 A 문서", "thread-a-finding", "a")
    second = _independent_finding("스레드 B 문서", "thread-b-finding", "b")
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    materialize(first, backend)
    registry_path = tmp_path / "plan/artifact-registry.json"
    registry_path.write_bytes(b"")
    with pytest.raises(MaterializationError, match="registry"):
        materialize(second, backend)
    restored = materialize(first, backend)
    assert {artifact.document_uuid for artifact in list_artifacts(restored)} == {
        list_artifacts(first)[0].document_uuid
    }
    snapshots = list((tmp_path / "plan/artifacts").glob("*/*.json"))
    assert len(snapshots) == 1


def test_missing_registry_cannot_hide_a_prior_committed_document(tmp_path: Path) -> None:
    first = _independent_finding("스레드 A 문서", "thread-a-finding", "a")
    second = _independent_finding("스레드 B 문서", "thread-b-finding", "b")
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    materialize(first, backend)
    (tmp_path / "plan/artifact-registry.json").unlink()
    with pytest.raises(MaterializationError, match="registry"):
        materialize(second, backend)
    restored = materialize(first, backend)
    assert list_artifacts(restored)[0].document_uuid == list_artifacts(first)[0].document_uuid


def test_snapshot_collision_rejected_when_existing_bytes_differ(tmp_path: Path) -> None:
    # Given a previously materialized immutable snapshot changed externally.
    registry = committed(initial())
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    materialize(registry, backend)
    snapshot = next(tmp_path.glob("plan/artifacts/*/*.json"))
    snapshot.write_text("corrupted")
    # When retrying, then the collision is surfaced and never overwritten.
    with pytest.raises(MaterializationError, match="Immutable snapshot differs"):
        materialize(registry, backend)
    assert snapshot.read_text() == "corrupted"


def test_numbering_exceeds_two_digits_without_reset_when_severity_changes() -> None:
    # Given a durable reserved counter.
    registry = ArtifactRegistry(next_numbers={ArtifactKind.FINDING: 100})
    # When a finding is created at a new severity.
    result = create(registry, draft().model_copy(update={"severity": "low"}), "hundred")
    # Then minimum width expands naturally and the counter is never reset.
    artifact = list_artifacts(result)[0]
    assert artifact.label == "FIND-100"
    assert artifact.current_path == "findings/low_100_cross-tenant-document-read.md"
    assert result.next_numbers[ArtifactKind.FINDING] == 101


def test_renaming_back_preserves_current_view_when_alias_matches(tmp_path: Path) -> None:
    # Given a finding renamed once and then restored to its original path.
    registry = committed(initial())
    artifact = list_artifacts(registry)[0]
    for severity in ("medium", "high"):
        current = list_artifacts(registry)[0]
        replacement = ArtifactDraft.model_validate(
            {**current.draft.model_dump(), "severity": severity}
        )
        registry = update_draft(
            registry,
            DraftUpdate(
                document_uuid=current.document_uuid,
                expected_draft_version=current.draft_version,
                draft=replacement,
            ),
            ACTOR,
        )
        registry = committed(registry)
    # When all views and aliases are materialized.
    materialize(registry, FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    # Then the live view is Markdown rather than a redirect to itself.
    assert (tmp_path / artifact.current_path).read_text().startswith("---\n")
    assert artifact.current_path not in list_artifacts(registry)[0].aliases


def test_non_verifier_cannot_write_verification_seal_fields() -> None:
    # create() must reject pre-filled seal fields
    for field, value in (
        ("verified_evidence_hashes", {"proof.http": "abc123"}),
        ("verified_scope_digest", "fake-scope"),
    ):
        forged = draft().model_copy(update={"metadata": {**draft().metadata, field: value}})
        with pytest.raises(ArtifactError, match="verification seal"):
            create(ArtifactRegistry(), forged, f"create-{field}")

    # Orchestrator / decepticon cannot forge seal fields via update_draft()
    registry = committed(initial())
    artifact = list_artifacts(registry)[0]
    forged_draft = artifact.draft.model_copy(
        update={
            "metadata": {
                **artifact.draft.metadata,
                "verified_evidence_hashes": {"proof.http": "forged"},
            }
        }
    )
    with pytest.raises(ArtifactError, match="verification seal"):
        update_draft(
            registry,
            DraftUpdate(
                document_uuid=artifact.document_uuid,
                expected_draft_version=artifact.draft_version,
                draft=forged_draft,
            ),
            ActorContext(actor="parent", role="decepticon"),
        )

    # Verifier role IS allowed to write seal fields
    sealed_registry = update_draft(
        registry,
        DraftUpdate(
            document_uuid=artifact.document_uuid,
            expected_draft_version=artifact.draft_version,
            draft=forged_draft,
        ),
        ActorContext(actor="run:verifier-1", role="finding_verifier"),
    )
    sealed_artifact = get_artifact(sealed_registry, artifact.document_uuid)
    assert sealed_artifact.draft.metadata["verified_evidence_hashes"] == {"proof.http": "forged"}
    sealed_registry = commit(
        sealed_registry,
        CommitRequest(
            document_uuid=sealed_artifact.document_uuid,
            expected_revision=sealed_artifact.revision,
            operation_key="commit-verifier-seal",
            reason="verifier seal",
        ),
        ActorContext(actor="run:verifier-1", role="finding_verifier"),
    )

    # Reporter editing other metadata silently preserves the verifier's seal fields
    committed_sealed = get_artifact(sealed_registry, artifact.document_uuid)
    reporter_draft = committed_sealed.draft.model_copy(
        update={
            "metadata": {
                **committed_sealed.draft.metadata,
                "verified_evidence_hashes": {"tampered": "nope"},
                "report_status": "complete",
            }
        }
    )
    reported_registry = update_draft(
        sealed_registry,
        DraftUpdate(
            document_uuid=committed_sealed.document_uuid,
            expected_draft_version=committed_sealed.draft_version,
            draft=reporter_draft,
        ),
        ActorContext(actor="run:reporter-1", role="finding_reporter"),
    )
    reported_artifact = get_artifact(reported_registry, artifact.document_uuid)
    assert reported_artifact.draft.metadata["verified_evidence_hashes"] == {"proof.http": "forged"}
    assert reported_artifact.draft.metadata["report_status"] == "complete"


def test_stale_thread_cannot_replace_another_registry(tmp_path: Path) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    created = initial()
    first = materialize(committed(created), backend)
    before = {p: p.read_bytes() for p in tmp_path.rglob("*") if p.is_file()}
    with pytest.raises(MaterializationError, match="registry conflict"):
        materialize(created, FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    assert {p: p.read_bytes() for p in tmp_path.rglob("*") if p.is_file()} == before
    assert materialize(first, backend).materialized


def test_stale_checkpoint_cannot_restore_older_view(tmp_path: Path) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    old = initial()
    current = materialize(committed(old), backend)
    with pytest.raises(MaterializationError, match="registry conflict"):
        materialize(old, backend)
    assert materialize(current, backend).materialized


def test_unreadable_registry_cannot_be_replaced(tmp_path: Path) -> None:
    path = tmp_path / "plan/artifact-registry.json"
    path.parent.mkdir()
    path.write_bytes(b"{")
    with pytest.raises(MaterializationError, match="registry"):
        materialize(committed(initial()), FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    assert path.read_bytes() == b"{"
    assert not (path.parent / "artifacts").exists()


def _committed_finding(title: str, slug: str, key: str) -> ArtifactRegistry:
    created = create(
        ArtifactRegistry(),
        draft().model_copy(update={"title": title, "slug": slug}),
        f"create-{key}",
    )
    return committed(created)


def _listed_ids(workspace: Path) -> set[str]:
    registry = ArtifactRegistry.model_validate_json(
        (workspace / "plan/artifact-registry.json").read_bytes()
    )
    return {str(artifact.document_uuid) for artifact in registry.artifacts.values()}


def test_second_thread_document_stays_listed_in_shared_workspace(tmp_path: Path) -> None:
    first = _committed_finding("스레드 A 문서", "thread-a-finding", "a")
    second = _committed_finding("스레드 B 문서", "thread-b-finding", "b")
    materialize(first, FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    materialize(second, FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    expected = {
        str(list_artifacts(first)[0].document_uuid),
        str(list_artifacts(second)[0].document_uuid),
    }
    assert _listed_ids(tmp_path) == expected


def test_concurrent_first_save_lists_both_thread_documents(tmp_path: Path) -> None:
    first = _committed_finding("스레드 A 문서", "thread-a-finding", "a")
    second = _committed_finding("스레드 B 문서", "thread-b-finding", "b")
    expected = {
        str(list_artifacts(first)[0].document_uuid),
        str(list_artifacts(second)[0].document_uuid),
    }
    barrier = Barrier(2)

    def publish(registry: ArtifactRegistry) -> None:
        barrier.wait()
        materialize(registry, FilesystemBackend(root_dir=tmp_path, virtual_mode=True))

    with ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(publish, first), pool.submit(publish, second)]
        for future in futures:
            future.result()
    assert _listed_ids(tmp_path) == expected


def _publish_registry(root: str, payload: str) -> None:
    materialize(
        ArtifactRegistry.model_validate_json(payload),
        FilesystemBackend(root_dir=root, virtual_mode=True),
    )


def test_independent_processes_keep_both_shared_workspace_documents(tmp_path: Path) -> None:
    from multiprocessing import get_context

    first = _committed_finding("스레드 A 문서", "thread-a-finding", "a")
    second = _committed_finding("스레드 B 문서", "thread-b-finding", "b")
    expected = {
        str(list_artifacts(first)[0].document_uuid),
        str(list_artifacts(second)[0].document_uuid),
    }
    context = get_context("spawn")
    workers = [
        context.Process(target=_publish_registry, args=(str(tmp_path), first.model_dump_json())),
        context.Process(target=_publish_registry, args=(str(tmp_path), second.model_dump_json())),
    ]
    for worker in workers:
        worker.start()
    for worker in workers:
        worker.join()
        assert worker.exitcode == 0
    assert _listed_ids(tmp_path) == expected


def test_missing_workspace_lock_support_fails_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import decepticon.artifacts.storage as storage

    monkeypatch.setattr(storage, "_lock_exclusive", None)
    with pytest.raises(MaterializationError, match="lock"):
        materialize(committed(initial()), FilesystemBackend(root_dir=tmp_path, virtual_mode=True))
    assert not (tmp_path / "plan/artifact-registry.json").exists()


def _committed_finding_body(title: str, slug: str, key: str, body: str) -> ArtifactRegistry:
    created = create(
        ArtifactRegistry(),
        draft().model_copy(update={"title": title, "slug": slug, "body": body}),
        f"create-{key}",
    )
    return committed(created)


def _assert_listed_views_match_revisions(workspace: Path) -> None:
    registry = ArtifactRegistry.model_validate_json(
        (workspace / "plan/artifact-registry.json").read_bytes()
    )
    for artifact in registry.artifacts.values():
        revision = artifact.revisions[-1]
        assert (workspace / revision.relative_path).read_text() == revision.markdown


def test_shared_workspace_same_view_path_keeps_first_revision_readable(tmp_path: Path) -> None:
    first = _committed_finding_body("스레드 A 문서", "shared-finding", "a", "# Body A unique")
    second = _committed_finding_body("스레드 B 문서", "shared-finding", "b", "# Body B unique")
    first_artifact = list_artifacts(first)[0]
    second_artifact = list_artifacts(second)[0]
    assert first_artifact.revisions[-1].relative_path == second_artifact.revisions[-1].relative_path
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    materialize(first, backend)
    with pytest.raises(MaterializationError, match="conflict"):
        materialize(second, backend)
    _assert_listed_views_match_revisions(tmp_path)
    assert _listed_ids(tmp_path) == {str(first_artifact.document_uuid)}
    assert not (tmp_path / f"plan/artifacts/{second_artifact.document_uuid}").exists()
    reopened = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    materialize(first, reopened)
    _assert_listed_views_match_revisions(tmp_path)
    assert (tmp_path / first_artifact.revisions[-1].relative_path).read_text() == (
        first_artifact.revisions[-1].markdown
    )


def test_renamed_alias_cannot_be_claimed_by_another_document(tmp_path: Path) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    registry = materialize(committed(initial()), backend)
    artifact = list_artifacts(registry)[0]
    alias = artifact.current_path
    changed = artifact.draft.model_copy(
        update={"severity": "medium", "slug": "tenant-document-disclosure"}
    )
    renamed = update_draft(
        registry,
        DraftUpdate(document_uuid=artifact.document_uuid, expected_draft_version=1, draft=changed),
        ACTOR,
    )
    published = materialize(committed(renamed), backend)
    current = list_artifacts(published)[0]
    alias_bytes = (tmp_path / alias).read_bytes()
    other = _committed_finding("다른 문서", "cross-tenant-document-read", "other")
    claimant = list_artifacts(other)[0]
    assert claimant.current_path == alias
    with pytest.raises(MaterializationError, match="registry conflict"):
        materialize(other, backend)
    assert (tmp_path / alias).read_bytes() == alias_bytes
    assert _listed_ids(tmp_path) == {str(artifact.document_uuid)}
    assert not (tmp_path / f"plan/artifacts/{claimant.document_uuid}").exists()
    assert alias_bytes.startswith(b"Moved to [")
    assert (tmp_path / current.revisions[-1].relative_path).read_bytes() == (
        current.revisions[-1].markdown.encode()
    )
    reopened = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    materialize(published, reopened)
    _assert_listed_views_match_revisions(tmp_path)
    assert (tmp_path / alias).read_bytes() == alias_bytes


def test_shared_workspace_views_match_each_revision_after_reopen(tmp_path: Path) -> None:
    first = _committed_finding_body("스레드 A 문서", "thread-a-finding", "a", "# Body A unique")
    second = _committed_finding_body("스레드 B 문서", "thread-b-finding", "b", "# Body B unique")
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    materialize(first, backend)
    materialize(second, backend)
    expected = {
        str(list_artifacts(first)[0].document_uuid),
        str(list_artifacts(second)[0].document_uuid),
    }
    assert _listed_ids(tmp_path) == expected
    _assert_listed_views_match_revisions(tmp_path)
    reopened = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    materialize(first, reopened)
    materialize(second, reopened)
    assert _listed_ids(tmp_path) == expected
    _assert_listed_views_match_revisions(tmp_path)


@pytest.mark.parametrize("wrapped", [False, True])
@pytest.mark.parametrize("fault", ["registry", "snapshot", "wrong_path", "wrong_upload"])
def test_ambiguous_transfer_cannot_confirm_publication(
    tmp_path: Path, wrapped: bool, fault: str
) -> None:
    from deepagents.backends.protocol import FileDownloadResponse, FileUploadResponse

    class AmbiguousBackend(FilesystemBackend):
        def download_files(self, paths: list[str]) -> list[FileDownloadResponse]:
            path = paths[0]
            if fault == "wrong_path":
                return [FileDownloadResponse(path="unrelated", error="file_not_found")]
            registry = path.endswith("artifact-registry.json")
            if (registry and fault == "registry") or (not registry and fault == "snapshot"):
                return [FileDownloadResponse(path=path)]
            return super().download_files(paths)

        def upload_files(self, files: list[tuple[str, bytes]]) -> list[FileUploadResponse]:
            if fault == "wrong_upload" and files[0][0].endswith(".md"):
                return [FileUploadResponse(path="unrelated")]
            return super().upload_files(files)

    files = AmbiguousBackend(root_dir=tmp_path, virtual_mode=True)
    backend = ArtifactFilesystemBackend(files, "/workspace/case") if wrapped else files
    with pytest.raises(MaterializationError):
        materialize(committed(initial()), backend)
    assert not list(tmp_path.rglob("artifact-registry.json"))
    if fault != "wrong_upload":
        assert not list(tmp_path.rglob("*.json"))


def test_registry_retry_requires_matching_preparation_and_prefix(tmp_path: Path) -> None:
    class InterruptedRegistry(FilesystemBackend):
        def upload_files(self, files):
            path, data = files[0]
            if path == "plan/artifact-registry.json":
                super().upload_files([(path, data[:55])])
                raise OSError("interrupted registry")
            return super().upload_files(files)

    first = committed(initial())
    with pytest.raises(MaterializationError, match="interrupted registry"):
        materialize(first, InterruptedRegistry(root_dir=tmp_path, virtual_mode=True))
    registry = tmp_path / "plan/artifact-registry.json"
    original = registry.read_bytes()
    assert len(original) == 55
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    with pytest.raises(MaterializationError):
        materialize(committed(initial()), backend)
    assert registry.read_bytes() == original
    registry.write_bytes(original[:-1] + b"!")
    with pytest.raises(MaterializationError):
        materialize(first, backend)
    registry.write_bytes(original)
    saved = materialize(first, backend)
    assert registry.read_bytes() == saved.model_dump_json(indent=2).encode()
    assert materialize(first, InterruptedRegistry(root_dir=tmp_path, virtual_mode=True)) == saved
    registry.write_bytes(original)
    with pytest.raises(MaterializationError):
        materialize(first, backend)


def test_retry_does_not_rewrite_unchanged_registry(tmp_path: Path) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    checkpoint = committed(initial())
    materialize(checkpoint, backend)
    path = tmp_path / "plan/artifact-registry.json"
    import os

    marker = tmp_path / "plan/.artifact-registry.pending"
    marker.write_text("v1:" + sha256(path.read_bytes()).hexdigest())
    os.utime(path, ns=(1_000_000_000, 1_000_000_000))
    materialize(checkpoint, backend)
    assert path.stat().st_mtime_ns == 1_000_000_000
    assert marker.read_bytes() == b"done"


@pytest.mark.parametrize("limit", [0, 7])
def test_truncation_after_registry_commit_is_not_an_interrupted_first_write(
    tmp_path: Path, limit: int
) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    first = committed(initial())
    materialize(first, backend)
    snapshot = next(tmp_path.glob("plan/artifacts/*/*.json"))
    damaged = snapshot.read_bytes()[:limit]
    snapshot.write_bytes(damaged)
    with pytest.raises(MaterializationError, match="Immutable snapshot differs"):
        materialize(first, backend)
    assert snapshot.read_bytes() == damaged
