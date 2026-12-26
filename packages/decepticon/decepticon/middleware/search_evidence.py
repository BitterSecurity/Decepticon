from __future__ import annotations

import hashlib
from typing import Literal
from uuid import UUID

import yaml
from deepagents.backends.protocol import BackendProtocol
from pydantic import BaseModel, ConfigDict, Field, JsonValue, TypeAdapter, ValidationError

from decepticon.artifacts import (
    ActorContext,
    Artifact,
    ArtifactDraft,
    ArtifactError,
    ArtifactKind,
    ArtifactRegistry,
    CommitRequest,
    DraftUpdate,
    canonical_content,
    commit,
    update_draft,
)
from decepticon.middleware.filesystem import (
    EngagementFilesystemBackend,
    _rebind_sandbox_per_run,
)
from decepticon.tools.reporting.evidence_contract import (
    _FrontmatterLoader,
    evidence_path,
)
from decepticon.tools.reporting.finding_quality import check_finding_content

_METADATA = TypeAdapter(dict[str, JsonValue])
_SERVER_FIELDS = frozenset(
    {
        "schema_version",
        "document_type",
        "document_uuid",
        "id",
        "revision",
        "content_hash",
        "title",
        "slug",
        "links",
        "severity",
    }
)
_VERIFIERS = frozenset({"verifier", "finding_verifier", "validator", "bugclaw_validator"})
_REPORTERS = frozenset({"report", "finding_reporter", "report_drafter"})
_ATTESTATION = "__decepticon_candidate_attestation"


class CandidateReference(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")
    document_uuid: UUID
    revision: int = Field(ge=1)
    content_hash: str = Field(pattern=r"^[a-f0-9]{64}$")


class CandidateAttestation(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")
    version: Literal[1]
    candidate: CandidateReference
    claim_sha256: str = Field(pattern=r"^[a-f0-9]{64}$")


def candidate_claim_hash(draft: ArtifactDraft) -> str:
    metadata = {key: value for key, value in draft.metadata.items() if key != "status"}
    return hashlib.sha256(
        canonical_content(draft.model_copy(update={"metadata": metadata}))
    ).hexdigest()


def _new_candidate_attestation(
    registry: ArtifactRegistry,
    artifact: Artifact,
    draft: ArtifactDraft,
    scope_digest: str | None,
) -> dict[str, JsonValue] | None:
    raw_reference = draft.metadata.get("candidate_verification")
    if raw_reference is None or raw_reference == artifact.draft.metadata.get(
        "candidate_verification"
    ):
        return None
    if raw_reference == artifact.revisions[-1].draft.metadata.get("candidate_verification"):
        return None
    try:
        reference = CandidateReference.model_validate(raw_reference)
    except ValidationError as error:
        raise ArtifactError(
            "Verifier candidate_verification must pin UUID, revision and hash"
        ) from error
    candidate = registry.artifacts.get(str(reference.document_uuid))
    if candidate is None or candidate.draft.kind not in {
        ArtifactKind.HYPOTHESIS,
        ArtifactKind.ATTACK_PLAN,
    }:
        raise ArtifactError("Verifier candidate reference must identify a registered HYP/AP")
    if candidate.revision != reference.revision or candidate.content_hash != reference.content_hash:
        raise ArtifactError("Verifier candidate reference must pin the current committed revision")
    if candidate.draft != candidate.revisions[-1].draft:
        raise ArtifactError("Commit candidate edits before independent verification")
    if (
        draft.metadata.get("result_kind") != "vulnerability"
        or draft.metadata.get("verification_status") != "verified"
    ):
        return None
    if not scope_digest or not draft.metadata.get("verified_evidence_hashes"):
        return None
    return CandidateAttestation(
        version=1,
        candidate=reference,
        claim_sha256=candidate_claim_hash(candidate.draft),
    ).model_dump(mode="json")


class SpecialistHandoff(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")
    context: ActorContext
    assignment: str
    scope_digest: str | None = None
    baseline_hashes: tuple[tuple[str, str], ...] = ()


class ProofContext(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")
    scope_digest: str | None = None
    run_id: str | None = None


def evidence_hashes(draft: ArtifactDraft, backend: BackendProtocol) -> dict[str, str]:
    paths: list[str] = []
    pointer = draft.metadata.get("evidence_pointer")
    if isinstance(pointer, str):
        paths.append(pointer)
    manifest = draft.metadata.get("evidence_manifest", [])
    if isinstance(manifest, list):
        for item in manifest:
            if isinstance(item, dict) and isinstance(item.get("path"), str):
                paths.append(str(item["path"]))
    hashes: dict[str, str] = {}
    for path in dict.fromkeys(paths):
        relative = evidence_path(path)
        response = backend.download_files(["/workspace/" + relative])
        if len(response) != 1 or response[0].error or response[0].content is None:
            raise ArtifactError(f"Missing exact evidence bytes: {relative}")
        hashes[relative] = hashlib.sha256(response[0].content).hexdigest()
    return hashes


def candidate_handoff_baselines(
    registry: ArtifactRegistry, backend: BackendProtocol, assignment: str
) -> tuple[tuple[str, str], ...]:
    baselines: list[tuple[str, str]] = []
    for artifact in registry.artifacts.values():
        if artifact.draft.kind != ArtifactKind.FINDING or not artifact.revisions:
            continue
        if (
            str(artifact.document_uuid) not in assignment
            and artifact.current_path not in assignment
        ):
            continue
        try:
            response = backend.download_files(["/workspace/" + artifact.current_path])
        except Exception as error:
            raise ArtifactError(
                "Cannot read assigned finding; call publish_artifacts before verifier task"
            ) from error
        if (
            len(response) != 1
            or response[0].error
            or response[0].content != artifact.revisions[-1].markdown.encode()
        ):
            raise ArtifactError(
                "Assigned finding differs from committed revision; call publish_artifacts before verifier task"
            )
        content = response[0].content
        if content is None:
            raise ArtifactError(
                "Assigned finding is missing; call publish_artifacts before verifier task"
            )
        baselines.append((str(artifact.document_uuid), hashlib.sha256(content).hexdigest()))
    return tuple(baselines)


def import_specialist_edits(
    registry: ArtifactRegistry, backend: BackendProtocol, handoff: SpecialistHandoff
) -> ArtifactRegistry:
    context = handoff.context
    if context.role not in _VERIFIERS | _REPORTERS:
        return registry
    for artifact in tuple(registry.artifacts.values()):
        if artifact.draft.kind != ArtifactKind.FINDING or not artifact.revisions:
            continue
        if (
            str(artifact.document_uuid) not in handoff.assignment
            and artifact.current_path not in handoff.assignment
        ):
            continue
        result = backend.read("/workspace/" + artifact.current_path, limit=10_000)
        if result.error or result.file_data is None:
            continue
        raw = result.file_data["content"]
        if raw == artifact.revisions[-1].markdown:
            continue
        operation_key = (
            f"{context.actor}:{artifact.document_uuid}:{hashlib.sha256(raw.encode()).hexdigest()}"
        )
        if operation_key in registry.operations:
            continue
        parts = raw.split("---", 2)
        if len(parts) != 3 or parts[0].strip():
            continue
        try:
            parsed = yaml.load(parts[1], Loader=_FrontmatterLoader)
        except yaml.YAMLError as error:
            raise ArtifactError("Specialist frontmatter is invalid YAML") from error
        metadata = _METADATA.validate_python(parsed)
        if metadata.get("document_uuid") != str(artifact.document_uuid):
            continue
        draft = ArtifactDraft.model_validate(
            {
                **artifact.draft.model_dump(mode="json"),
                "title": metadata.get("title", artifact.draft.title),
                "severity": metadata.get("severity", artifact.draft.severity),
                "body": parts[2].strip(),
                "metadata": {
                    key: value
                    for key, value in metadata.items()
                    if key not in _SERVER_FIELDS | {_ATTESTATION}
                },
            }
        )
        role = "reporter" if context.role in _REPORTERS else "finding_verifier"
        if role == "finding_verifier":
            hashes = evidence_hashes(draft, backend)
            if draft.metadata.get("verification_status") == "verified" and not hashes:
                raise ArtifactError(
                    "Verified finding has no evidence_pointer or evidence_manifest; "
                    "record evidence files before sealing the verification verdict."
                )
            draft = draft.model_copy(
                update={
                    "metadata": {
                        **draft.metadata,
                        "verified_evidence_hashes": hashes,
                        "verified_scope_digest": handoff.scope_digest,
                    }
                }
            )
            baseline = dict(handoff.baseline_hashes).get(str(artifact.document_uuid))
            attestation = (
                _new_candidate_attestation(registry, artifact, draft, handoff.scope_digest)
                if baseline == hashlib.sha256(artifact.revisions[-1].markdown.encode()).hexdigest()
                else None
            )
            if attestation is not None:
                draft = draft.model_copy(
                    update={"metadata": {**draft.metadata, _ATTESTATION: attestation}}
                )
        actor = context.model_copy(update={"role": role})
        registry = update_draft(
            registry,
            DraftUpdate(
                document_uuid=artifact.document_uuid,
                expected_draft_version=artifact.draft_version,
                draft=draft,
            ),
            actor,
        )
        registry = commit(
            registry,
            CommitRequest(
                document_uuid=artifact.document_uuid,
                expected_revision=artifact.revision,
                operation_key=operation_key,
                reason="Capture independently returned specialist document",
            ),
            actor,
        )
    return registry


def _verified_finding(artifact: Artifact, backend: BackendProtocol, context: ProofContext) -> bool:
    if artifact.draft.kind != ArtifactKind.FINDING or not artifact.revisions:
        return False
    latest = artifact.revisions[-1]
    if artifact.draft != latest.draft:
        return False
    verdicts = [version for version in artifact.revisions if version.author.role in _VERIFIERS]
    if not verdicts or verdicts[-1].draft.metadata.get("verification_status") != "verified":
        return False
    verified = verdicts[-1]
    if (
        latest.draft.title != verified.draft.title
        or latest.draft.slug != verified.draft.slug
        or latest.draft.severity != verified.draft.severity
        or latest.draft.body != verified.draft.body
    ):
        return False
    if context.run_id is not None and not verified.author.actor.startswith(context.run_id + ":"):
        return False
    if verified.draft.metadata.get("verified_scope_digest") != context.scope_digest:
        return False
    try:
        hashes = evidence_hashes(latest.draft, backend)
    except ArtifactError:
        return False
    if (
        not verified.draft.metadata.get("verified_evidence_hashes")
        or verified.draft.metadata["verified_evidence_hashes"] != hashes
    ):
        return False
    if (
        latest.draft.metadata.get("verification_status") != "verified"
        or latest.draft.metadata.get("result_kind") != "vulnerability"
    ):
        return False
    evidence_fields = (
        "evidence_pointer",
        "evidence_manifest",
        "affected_target",
        "affected_component",
    )
    if any(
        latest.draft.metadata.get(key) != verified.draft.metadata.get(key)
        for key in evidence_fields
    ):
        return False
    return not check_finding_content(
        artifact.current_path,
        latest.markdown,
        evidence_exists=lambda path: _exists(backend, path),
    )


def verified_candidate(
    registry: ArtifactRegistry,
    backend: BackendProtocol,
    candidate: Artifact,
    context: ProofContext,
) -> bool:
    if not context.run_id or not context.scope_digest:
        return False
    if (
        candidate.draft.kind not in {ArtifactKind.HYPOTHESIS, ArtifactKind.ATTACK_PLAN}
        or not candidate.revisions
    ):
        return False
    if candidate.draft != candidate.revisions[-1].draft:
        return False
    claim_hash = candidate_claim_hash(candidate.draft)
    for finding in registry.artifacts.values():
        if finding.draft.kind != ArtifactKind.FINDING or not finding.revisions:
            continue
        verified = next(
            (
                revision
                for revision in reversed(finding.revisions)
                if revision.author.role in _VERIFIERS
            ),
            None,
        )
        if verified is None:
            continue
        try:
            attestation = CandidateAttestation.model_validate(
                verified.draft.metadata.get(_ATTESTATION)
            )
        except ValidationError:
            continue
        reference = attestation.candidate
        if (
            reference.document_uuid != candidate.document_uuid
            or attestation.claim_sha256 != claim_hash
        ):
            continue
        if reference.revision < 1 or reference.revision > candidate.revision:
            continue
        source = candidate.revisions[reference.revision - 1]
        if (
            source.content_hash != reference.content_hash
            or candidate_claim_hash(source.draft) != claim_hash
        ):
            continue
        if finding.revisions[-1].draft.metadata.get(
            "candidate_verification"
        ) != reference.model_dump(mode="json"):
            continue
        if not _verified_finding(finding, backend, context):
            continue
        return True
    return False


def qualifying_findings(
    registry: ArtifactRegistry, backend: BackendProtocol, context: ProofContext
) -> tuple[str, ...]:
    matches: list[str] = []
    for artifact in registry.artifacts.values():
        if artifact.draft.kind != ArtifactKind.FINDING or not artifact.revisions:
            continue
        latest = artifact.revisions[-1]
        draft = latest.draft
        verdicts = [version for version in artifact.revisions if version.author.role in _VERIFIERS]
        if not verdicts or verdicts[-1].draft.metadata.get("verification_status") != "verified":
            continue
        if context.run_id is not None and not verdicts[-1].author.actor.startswith(
            context.run_id + ":"
        ):
            continue
        verified = verdicts[-1].draft
        if verified.metadata.get("verified_scope_digest") != context.scope_digest:
            continue
        if not verified.metadata.get("verified_evidence_hashes") or verified.metadata[
            "verified_evidence_hashes"
        ] != evidence_hashes(draft, backend):
            continue
        if (
            draft.metadata.get("verification_status") != "verified"
            or draft.metadata.get("result_kind") != "vulnerability"
        ):
            continue
        if draft.severity not in {"high", "critical"} or verified.severity not in {
            "high",
            "critical",
        }:
            continue
        if draft.severity == "critical" and verified.severity != "critical":
            continue
        evidence_fields = (
            "evidence_pointer",
            "evidence_manifest",
            "affected_target",
            "affected_component",
        )
        if any(draft.metadata.get(key) != verified.metadata.get(key) for key in evidence_fields):
            continue
        score = draft.metadata.get("cvss_score")
        if isinstance(score, bool) or not isinstance(score, (int, float)) or score < 7:
            continue
        if check_finding_content(
            artifact.current_path,
            latest.markdown,
            evidence_exists=lambda path: _exists(backend, path),
        ):
            continue
        matches.append(str(artifact.document_uuid))
    return tuple(matches)


def _exists(backend: BackendProtocol, path: str) -> bool:
    result = backend.read("/workspace/" + path, limit=1)
    return result.error is None and result.file_data is not None


def scoped_backend(backend: BackendProtocol, workspace: str | None) -> BackendProtocol:
    return EngagementFilesystemBackend(_rebind_sandbox_per_run(backend), workspace)
