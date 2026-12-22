import json
from pathlib import Path

import pytest
from deepagents.backends import FilesystemBackend
from deepagents.backends.protocol import BackendProtocol

from decepticon.artifacts import (
    ActorContext,
    ArtifactDraft,
    ArtifactError,
    ArtifactKind,
    ArtifactRegistry,
    CommitRequest,
    DraftUpdate,
    commit,
    create,
    list_artifacts,
    update_draft,
)
from decepticon.middleware.artifact_tools import persist_artifacts
from decepticon.middleware.search_evidence import (
    ProofContext,
    SpecialistHandoff,
    candidate_handoff_baselines,
    import_specialist_edits,
    qualifying_findings,
    scoped_backend,
    verified_candidate,
)

SCOPE = "a" * 64


def candidate(tmp_path: Path) -> tuple[ArtifactRegistry, BackendProtocol]:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    draft = ArtifactDraft(
        kind=ArtifactKind.FINDING,
        title="Cross-tenant document read",
        slug="cross-tenant-document-read",
        severity="high",
        body="## Summary\nCross-tenant read.\n## Verification\nPending.\n## Impact\nPrivate document disclosed.\n## Remediation\nEnforce tenant scope.",
        metadata={
            "result_kind": "vulnerability",
            "verification_status": "unverified",
            "verification_rationale": "pending",
            "report_status": "complete",
            "cvss_score": 7.5,
            "cvss_vector": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:N/A:N",
            "cvss_version": "3.1",
            "affected_target": "fixture.invalid",
            "evidence_pointer": "findings/evidence/proof.http",
            "evidence_manifest": [{"path": "findings/evidence/control.http", "role": "control"}],
        },
    )
    registry = create(ArtifactRegistry(), draft, "candidate")
    artifact = list_artifacts(registry)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=artifact.document_uuid,
            expected_revision=0,
            operation_key="commit",
            reason="candidate handoff",
        ),
        ActorContext(actor="producer", role="decepticon"),
    )
    registry = persist_artifacts(registry, backend, "/workspace/engagement")
    scoped = scoped_backend(backend, "/workspace/engagement")
    scoped.write(
        "/workspace/findings/evidence/proof.http", "HTTP/1.1 200 OK\nOther test tenant document"
    )
    scoped.write("/workspace/findings/evidence/control.http", "HTTP/1.1 403 Forbidden")
    return registry, scoped


def verify(registry: ArtifactRegistry, backend: BackendProtocol) -> ArtifactRegistry:
    artifact = list_artifacts(registry)[0]
    backend.edit(
        "/workspace/" + artifact.current_path,
        '"verification_status": "unverified"',
        '"verification_status": "verified"',
    )
    backend.edit(
        "/workspace/" + artifact.current_path,
        '"verification_rationale": "pending"',
        '"verification_rationale": "Positive and matched negative control reproduced"',
    )
    return import_specialist_edits(
        registry,
        backend,
        SpecialistHandoff(
            context=ActorContext(actor="run:verifier-task", role="finding_verifier"),
            assignment=artifact.current_path,
            scope_digest=SCOPE,
        ),
    )


def test_high_goal_when_independent_verifier_returns_unchanged_evidence(tmp_path: Path) -> None:
    registry, backend = candidate(tmp_path)
    verified = verify(registry, backend)
    assert qualifying_findings(
        verified, backend, ProofContext(scope_digest=SCOPE, run_id="run")
    ) == (str(list_artifacts(verified)[0].document_uuid),)
    assert list_artifacts(verified)[0].revisions[-1].author.role == "finding_verifier"


def test_high_goal_when_only_producer_claim_exists(tmp_path: Path) -> None:
    registry, backend = candidate(tmp_path)
    assert qualifying_findings(registry, backend, ProofContext(scope_digest=SCOPE)) == ()


def test_high_goal_when_evidence_changes_after_verification(tmp_path: Path) -> None:
    registry, backend = candidate(tmp_path)
    verified = verify(registry, backend)
    backend.edit(
        "/workspace/findings/evidence/proof.http",
        "Other test tenant document",
        "New response without proof",
    )
    assert qualifying_findings(verified, backend, ProofContext(scope_digest=SCOPE)) == ()


def test_high_goal_when_authorized_scope_changes(tmp_path: Path) -> None:
    registry, backend = candidate(tmp_path)
    verified = verify(registry, backend)
    assert qualifying_findings(verified, backend, ProofContext(scope_digest="b" * 64)) == ()


def test_verifier_import_when_edit_is_outside_assignment(tmp_path: Path) -> None:
    registry, backend = candidate(tmp_path)
    artifact = list_artifacts(registry)[0]
    backend.edit(
        "/workspace/" + artifact.current_path,
        '"verification_status": "unverified"',
        '"verification_status": "verified"',
    )
    result = import_specialist_edits(
        registry,
        backend,
        SpecialistHandoff(
            context=ActorContext(actor="other-task", role="finding_verifier"),
            assignment="findings/another-finding.md",
        ),
    )
    assert list_artifacts(result)[0].revision == 1


def test_candidate_attestation_requires_new_verifier_reference(tmp_path: Path) -> None:
    registry, backend = candidate(tmp_path)
    hypothesis = ArtifactDraft(
        kind=ArtifactKind.HYPOTHESIS,
        title="Alternate path",
        slug="alternate-path",
        body="A specific path and expected behavior.",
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
    reference = {
        "document_uuid": str(item.document_uuid),
        "revision": item.revision + 1,
        "content_hash": list_artifacts(registry, ArtifactKind.HYPOTHESIS)[0].content_hash,
    }
    finding = list_artifacts(registry, ArtifactKind.FINDING)[0]
    baselines = candidate_handoff_baselines(registry, backend, finding.current_path)
    backend.edit(
        "/workspace/" + finding.current_path,
        '"verification_status": "unverified"',
        '"verification_status": "verified"',
    )
    backend.edit(
        "/workspace/" + finding.current_path,
        '"verification_rationale": "pending"',
        '"verification_rationale": "Reproduced the candidate with matched control"',
    )
    backend.edit(
        "/workspace/" + finding.current_path,
        '"result_kind": "vulnerability"',
        '"candidate_verification": ' + json.dumps(reference) + '\n"result_kind": "vulnerability"',
    )
    handoff = SpecialistHandoff(
        context=ActorContext(actor="run:verifier-task", role="finding_verifier"),
        assignment=finding.current_path,
        scope_digest=SCOPE,
        baseline_hashes=baselines,
    )
    unstamped = import_specialist_edits(
        registry, backend, handoff.model_copy(update={"baseline_hashes": ()})
    )
    assert (
        "__decepticon_candidate_attestation"
        not in list_artifacts(unstamped, ArtifactKind.FINDING)[0].revisions[-1].draft.metadata
    )
    verified = import_specialist_edits(registry, backend, handoff)
    assert import_specialist_edits(verified, backend, handoff) == verified
    verified_item = list_artifacts(verified, ArtifactKind.HYPOTHESIS)[0]
    closed = update_draft(
        verified,
        DraftUpdate(
            document_uuid=item.document_uuid,
            expected_draft_version=verified_item.draft_version,
            draft=hypothesis.model_copy(update={"metadata": {"status": "independently_verified"}}),
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    closed = commit(
        closed,
        CommitRequest(
            document_uuid=item.document_uuid,
            expected_revision=1,
            operation_key="hypothesis-verified",
            reason="independent verdict",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    assert verified_candidate(
        closed,
        backend,
        list_artifacts(closed, ArtifactKind.HYPOTHESIS)[0],
        ProofContext(scope_digest=SCOPE, run_id="run"),
    )
    assert not verified_candidate(
        closed,
        backend,
        list_artifacts(closed, ArtifactKind.HYPOTHESIS)[0],
        ProofContext(scope_digest=SCOPE, run_id="another-run"),
    )
    assert not verified_candidate(
        closed,
        backend,
        list_artifacts(closed, ArtifactKind.HYPOTHESIS)[0],
        ProofContext(scope_digest="b" * 64, run_id="run"),
    )
    assert not verified_candidate(
        closed,
        backend,
        list_artifacts(closed, ArtifactKind.HYPOTHESIS)[0],
        ProofContext(scope_digest=SCOPE),
    )
    assert verified_candidate(
        ArtifactRegistry.model_validate_json(closed.model_dump_json()),
        backend,
        list_artifacts(closed, ArtifactKind.HYPOTHESIS)[0],
        ProofContext(scope_digest=SCOPE, run_id="run"),
    )
    changed = update_draft(
        closed,
        DraftUpdate(
            document_uuid=item.document_uuid,
            expected_draft_version=list_artifacts(closed, ArtifactKind.HYPOTHESIS)[0].draft_version,
            draft=hypothesis.model_copy(
                update={
                    "body": "A different claim.",
                    "metadata": {"status": "independently_verified"},
                }
            ),
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    assert not verified_candidate(
        changed,
        backend,
        list_artifacts(changed, ArtifactKind.HYPOTHESIS)[0],
        ProofContext(scope_digest=SCOPE, run_id="run"),
    )
    changed = commit(
        changed,
        CommitRequest(
            document_uuid=item.document_uuid,
            expected_revision=2,
            operation_key="changed-claim",
            reason="new claim",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    assert not verified_candidate(
        changed,
        backend,
        list_artifacts(changed, ArtifactKind.HYPOTHESIS)[0],
        ProofContext(scope_digest=SCOPE, run_id="run"),
    )

    finding = list_artifacts(closed, ArtifactKind.FINDING)[0]
    backend.write("/workspace/" + finding.current_path, finding.revisions[-1].markdown)
    backend.edit(
        "/workspace/" + finding.current_path,
        "Private document disclosed.",
        "Private document disclosed to another tenant.",
    )
    reported = import_specialist_edits(
        closed,
        backend,
        SpecialistHandoff(
            context=ActorContext(actor="run:reporter-task", role="finding_reporter"),
            assignment=finding.current_path,
            scope_digest=SCOPE,
        ),
    )
    assert not verified_candidate(
        reported,
        backend,
        list_artifacts(reported, ArtifactKind.HYPOTHESIS)[0],
        ProofContext(scope_digest=SCOPE, run_id="run"),
    )

    backend.write("/workspace/" + finding.current_path, finding.revisions[-1].markdown)
    backend.edit(
        "/workspace/" + finding.current_path,
        '"verification_rationale": "Reproduced the candidate with matched control"',
        '"verification_rationale": "Reconfirmed evidence but did not renew candidate attestation"',
    )
    revised = import_specialist_edits(closed, backend, handoff)
    assert (
        "__decepticon_candidate_attestation"
        not in list_artifacts(revised, ArtifactKind.FINDING)[0].revisions[-1].draft.metadata
    )
    assert not verified_candidate(
        revised,
        backend,
        list_artifacts(revised, ArtifactKind.HYPOTHESIS)[0],
        ProofContext(scope_digest=SCOPE, run_id="run"),
    )

    backend.edit("/workspace/findings/evidence/proof.http", "Other test tenant document", "Changed")
    assert not verified_candidate(
        closed,
        backend,
        list_artifacts(closed, ArtifactKind.HYPOTHESIS)[0],
        ProofContext(scope_digest=SCOPE, run_id="run"),
    )


def test_prefilled_candidate_reference_cannot_become_verifier_attestation(tmp_path: Path) -> None:
    registry, backend = candidate(tmp_path)
    hypothesis = ArtifactDraft(
        kind=ArtifactKind.HYPOTHESIS,
        title="Alternate path",
        slug="alternate-path",
        body="Candidate claim.",
        metadata={"status": "independently_verified"},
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
    reference = {
        "document_uuid": str(item.document_uuid),
        "revision": item.revision,
        "content_hash": item.content_hash,
    }
    metadata = {
        **finding.draft.metadata,
        "candidate_verification": reference,
        "__decepticon_candidate_attestation": {
            "version": 1,
            "candidate": reference,
            "claim_sha256": "0" * 64,
        },
    }
    registry = update_draft(
        registry,
        DraftUpdate(
            document_uuid=finding.document_uuid,
            expected_draft_version=finding.draft_version,
            draft=finding.draft.model_copy(update={"metadata": metadata}),
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=finding.document_uuid,
            expected_revision=1,
            operation_key="prefill",
            reason="producer prefill",
        ),
        ActorContext(actor="decepticon", role="decepticon"),
    )
    finding = list_artifacts(registry, ArtifactKind.FINDING)[0]
    backend.write("/workspace/" + finding.current_path, finding.revisions[-1].markdown)
    backend.edit(
        "/workspace/" + finding.current_path,
        '"verification_status": "unverified"',
        '"verification_status": "verified"',
    )
    backend.edit(
        "/workspace/" + finding.current_path,
        '"verification_rationale": "pending"',
        '"verification_rationale": "Reproduced the claim and control"',
    )
    imported = import_specialist_edits(
        registry,
        backend,
        SpecialistHandoff(
            context=ActorContext(actor="run:verifier-task", role="finding_verifier"),
            assignment=finding.current_path,
            scope_digest=SCOPE,
        ),
    )
    latest = list_artifacts(imported, ArtifactKind.FINDING)[0].revisions[-1]
    assert "__decepticon_candidate_attestation" not in latest.draft.metadata
    assert not verified_candidate(
        imported, backend, item, ProofContext(scope_digest=SCOPE, run_id="run")
    )


def test_verifier_seal_rejected_when_verified_finding_has_no_evidence(tmp_path: Path) -> None:
    backend = FilesystemBackend(root_dir=tmp_path, virtual_mode=True)
    draft = ArtifactDraft(
        kind=ArtifactKind.FINDING,
        title="SQLi without evidence manifest",
        slug="sqli-without-evidence-manifest",
        severity="high",
        body="## Summary\nSQLi.\n## Verification\nPending.",
        metadata={
            "result_kind": "vulnerability",
            "verification_status": "unverified",
            "cvss_score": 7.5,
            "affected_target": "fixture.invalid",
        },
    )
    registry = create(ArtifactRegistry(), draft, "candidate-no-evidence")
    artifact = list_artifacts(registry)[0]
    registry = commit(
        registry,
        CommitRequest(
            document_uuid=artifact.document_uuid,
            expected_revision=0,
            operation_key="commit-no-evidence",
            reason="candidate handoff",
        ),
        ActorContext(actor="producer", role="decepticon"),
    )
    registry = persist_artifacts(registry, backend, "/workspace/engagement")
    scoped = scoped_backend(backend, "/workspace/engagement")

    # Marking verified without evidence_pointer or evidence_manifest must fail closed
    scoped.edit(
        "/workspace/" + artifact.current_path,
        '"verification_status": "unverified"',
        '"verification_status": "verified"',
    )
    with pytest.raises(ArtifactError, match="no evidence_pointer or evidence_manifest"):
        import_specialist_edits(
            registry,
            scoped,
            SpecialistHandoff(
                context=ActorContext(actor="run:verifier-task", role="finding_verifier"),
                assignment=artifact.current_path,
                scope_digest=SCOPE,
            ),
        )

    # Non-verified verdicts (e.g. refuted) without evidence remain allowed
    scoped.edit(
        "/workspace/" + artifact.current_path,
        '"verification_status": "verified"',
        '"verification_status": "refuted"',
    )
    refuted = import_specialist_edits(
        registry,
        scoped,
        SpecialistHandoff(
            context=ActorContext(actor="run:verifier-task", role="finding_verifier"),
            assignment=artifact.current_path,
            scope_digest=SCOPE,
        ),
    )
    assert (
        list_artifacts(refuted)[0].revisions[-1].draft.metadata["verification_status"] == "refuted"
    )
