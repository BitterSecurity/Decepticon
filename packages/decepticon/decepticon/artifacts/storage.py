"""Retryable filesystem projections; checkpoint remains the single-writer authority."""

import json
from dataclasses import dataclass
from hashlib import sha256
from pathlib import Path
from posixpath import dirname, relpath
from typing import Final, override

from deepagents.backends.protocol import BackendProtocol
from pydantic import ValidationError

from .models import (
    Artifact,
    ArtifactKind,
    ArtifactRegistry,
    InformationLogEntry,
    InformationLogProjection,
    OperationReceipt,
)
from .render import INFO_PATH, render_info_log

_PENDING: Final = "plan/.artifact-registry.pending"
REGISTRY_PATH: Final = "plan/artifact-registry.json"


@dataclass(frozen=True, slots=True)
class MaterializationError(RuntimeError):
    path: str
    detail: str

    @override
    def __str__(self) -> str:
        return f"Cannot materialize {self.path}: {self.detail}"


def _upload(backend: BackendProtocol, path: str, content: bytes) -> None:
    try:
        responses = backend.upload_files([(path, content)])
    except Exception as error:
        raise MaterializationError(path, str(error)) from error
    if len(responses) != 1 or responses[0].path != path:
        raise MaterializationError(path, "Unconfirmed upload response")
    if responses[0].error is not None:
        raise MaterializationError(path, str(responses))


def _snapshot(backend: BackendProtocol, path: str, content: bytes, *, confirmed: bool) -> None:
    try:
        responses = backend.download_files([path])
    except Exception as error:
        raise MaterializationError(path, str(error)) from error
    if len(responses) != 1:
        raise MaterializationError(path, "Missing download response")
    response = responses[0]
    if response.path != path or (response.error is None and response.content is None):
        raise MaterializationError(path, "Unconfirmed snapshot response")
    if response.error == "file_not_found":
        _upload(backend, path, content)
    elif response.error is not None:
        raise MaterializationError(path, response.error)
    elif response.content != content:
        existing = response.content or b""
        # A truncated leftover is recoverable only when it is a prefix of this
        # revision. Parsed leftovers must also keep the same document identity.
        if (
            not confirmed
            and content.startswith(existing)
            and _snapshot_prefix_matches(existing, content)
        ):
            _upload(backend, path, content)
        else:
            raise MaterializationError(path, "Immutable snapshot differs")


def _snapshot_prefix_matches(existing: bytes, content: bytes) -> bool:
    if not existing:
        return True
    try:
        parsed = json.loads(existing)
        expected = json.loads(content)
    except ValueError:
        return True
    if not isinstance(parsed, dict) or not isinstance(expected, dict):
        return False
    for key in ("document_uuid", "revision"):
        if key in parsed and parsed[key] != expected.get(key):
            return False
    return True


def _relative_publication_path(path: str) -> str | None:
    text = path.replace("\\", "/").lstrip("/")
    if text.startswith("workspace/"):
        text = text[len("workspace/") :]
    for marker in (
        "plan/artifacts/",
        "findings/",
        "plan/hypotheses/",
        "plan/attack-plans/",
        "report/",
    ):
        index = text.find(marker)
        if index != -1:
            return text[index:]
    return None


def _checkpoint_publication_paths(registry: ArtifactRegistry) -> set[str]:
    paths: set[str] = set()
    for artifact in registry.artifacts.values():
        for revision in artifact.revisions:
            paths.add(f"plan/artifacts/{artifact.document_uuid}/{revision.revision:06}.json")
            if artifact.draft.kind != ArtifactKind.INFO_ENTRY:
                paths.add(revision.relative_path)
        paths.update(artifact.aliases)
    if any(
        artifact.draft.kind == ArtifactKind.INFO_ENTRY and artifact.revisions
        for artifact in registry.artifacts.values()
    ):
        paths.add(INFO_PATH)
    for entry in (*registry.information_log_history, registry.information_log):
        if entry is not None:
            paths.add(f"plan/artifacts/{entry.document_uuid}/{entry.revision:06}.json")
    return paths


def _glob_publication_files(backend: BackendProtocol, pattern: str, path: str) -> set[str]:
    try:
        result = backend.glob(pattern, path)
    except NotImplementedError as error:
        raise MaterializationError(REGISTRY_PATH, "Cannot list existing artifacts") from error
    except Exception as error:
        raise MaterializationError(REGISTRY_PATH, "Cannot list existing artifacts") from error
    if result.truncated:
        raise MaterializationError(REGISTRY_PATH, "Cannot list existing artifacts")
    if result.error:
        detail = result.error.lower()
        if "not found" in detail or "path_not_found" in detail:
            return set()
        raise MaterializationError(REGISTRY_PATH, "Cannot list existing artifacts")
    found: set[str] = set()
    for item in result.matches or []:
        raw = item["path"] if isinstance(item, dict) else item.path
        relative = _relative_publication_path(str(raw))
        if relative is not None:
            found.add(relative)
    return found


def _require_unproven_registry_recovery(
    registry: ArtifactRegistry, backend: BackendProtocol
) -> None:
    """Empty or missing registry bytes cannot prove this is a first publication."""
    existing = set()
    existing |= _glob_publication_files(backend, "**/*.json", "/plan/artifacts")
    existing |= _glob_publication_files(backend, "**/*.md", "/findings")
    existing |= _glob_publication_files(backend, "**/*.md", "/plan")
    existing |= _glob_publication_files(backend, "**/*.md", "/report")
    covered = _checkpoint_publication_paths(registry)
    info_prefix = f"plan/artifacts/{registry.information_log_uuid}/"
    foreign = {
        path for path in existing if path not in covered and not path.startswith(info_prefix)
    }
    if foreign:
        raise MaterializationError(REGISTRY_PATH, "Cannot read existing registry")


def _intent(data: bytes) -> bytes:
    return b"v1:" + sha256(data).hexdigest().encode()


def _prepared(backend: BackendProtocol, data: bytes) -> bool:
    try:
        responses = backend.download_files([_PENDING])
    except Exception as error:
        raise MaterializationError(_PENDING, "Cannot verify registry preparation") from error
    if len(responses) != 1 or responses[0].path != _PENDING:
        raise MaterializationError(_PENDING, "Unconfirmed preparation response")
    response = responses[0]
    if response.error == "file_not_found":
        return False
    if response.error is not None or response.content is None:
        raise MaterializationError(_PENDING, "Cannot read registry preparation")
    return response.content == _intent(data)


def _load_registry(
    backend: BackendProtocol, checkpoint: ArtifactRegistry
) -> ArtifactRegistry | None:
    try:
        responses = backend.download_files([REGISTRY_PATH])
    except Exception as error:
        raise MaterializationError(REGISTRY_PATH, "Cannot read existing registry") from error
    if len(responses) != 1:
        raise MaterializationError(REGISTRY_PATH, "Missing registry response")
    response = responses[0]
    if response.path != REGISTRY_PATH:
        raise MaterializationError(REGISTRY_PATH, "Unconfirmed registry response")
    if response.error == "file_not_found" or (response.error is None and response.content == b""):
        _require_unproven_registry_recovery(checkpoint, backend)
        return None
    if response.error is not None or not response.content:
        raise MaterializationError(REGISTRY_PATH, "Cannot read existing registry")
    try:
        previous = ArtifactRegistry.model_validate_json(response.content)
    except ValueError:
        # An unfinished write is repairable only from the exact checkpoint.
        # The workspace marker alone is never a source of document contents.
        candidate = checkpoint.model_copy(update={"materialized": True})
        data = candidate.model_dump_json(indent=2).encode()
        if data.startswith(response.content) and _prepared(backend, data):
            _require_unproven_registry_recovery(checkpoint, backend)
            return None
        raise MaterializationError(REGISTRY_PATH, "Invalid existing registry") from None
    return previous


def _artifact_covers(newer: Artifact, older: Artifact) -> bool:
    return (
        newer.document_uuid == older.document_uuid
        and newer.number == older.number
        and older.revisions == newer.revisions[: older.revision]
        and (
            newer.draft_version > older.draft_version
            or (newer.draft_version == older.draft_version and newer.draft == older.draft)
        )
    )


def _operation_covered(newer: ArtifactRegistry, key: str, receipt: OperationReceipt) -> bool:
    if newer.operations.get(key) == receipt:
        return True
    return newer.operations.get(f"{receipt.document_uuid}:{key}") == receipt


def _registry_covers(newer: ArtifactRegistry, older: ArtifactRegistry) -> bool:
    for key, receipt in older.operations.items():
        if not _operation_covered(newer, key, receipt):
            return False
    for key, old in older.artifacts.items():
        current = newer.artifacts.get(key)
        if current is None or not _artifact_covers(current, old):
            return False
    return True


def _merge_registries(disk: ArtifactRegistry, checkpoint: ArtifactRegistry) -> ArtifactRegistry:
    conflict = MaterializationError(REGISTRY_PATH, "Artifact registry conflict")
    artifacts = dict(disk.artifacts)
    for key, incoming in checkpoint.artifacts.items():
        existing = artifacts.get(key)
        if existing is None:
            artifacts[key] = incoming
        elif _artifact_covers(incoming, existing):
            artifacts[key] = incoming
        elif not _artifact_covers(existing, incoming):
            raise conflict
    operations = dict(checkpoint.operations)
    for key, receipt in disk.operations.items():
        prior = operations.get(key)
        if prior is None or prior == receipt:
            operations[key] = receipt
        else:
            operations[f"{receipt.document_uuid}:{key}"] = receipt
    next_numbers = dict(disk.next_numbers)
    for kind, value in checkpoint.next_numbers.items():
        next_numbers[kind] = max(next_numbers.get(kind, 0), value)
    merged = disk.model_copy(
        update={
            "artifacts": artifacts,
            "operations": operations,
            "next_numbers": next_numbers,
            "materialized": False,
        },
        deep=True,
    )
    try:
        return ArtifactRegistry.model_validate(merged.model_dump())
    except ValidationError:
        raise conflict from None


def _disk_only_adds_independent_documents(
    disk: ArtifactRegistry, checkpoint: ArtifactRegistry
) -> bool:
    extra = set(disk.artifacts) - set(checkpoint.artifacts)
    return bool(extra) and all(
        key in disk.artifacts and _artifact_covers(disk.artifacts[key], artifact)
        for key, artifact in checkpoint.artifacts.items()
    )


def _reconcile_registry(
    checkpoint: ArtifactRegistry, disk: ArtifactRegistry | None
) -> ArtifactRegistry:
    """Keep same-history stale checkpoints out; merge independent shared-workspace writers."""
    if disk is None:
        return checkpoint
    conflict = MaterializationError(REGISTRY_PATH, "Artifact registry conflict")
    checkpoint_covers_disk = _registry_covers(checkpoint, disk)
    disk_covers_checkpoint = _registry_covers(disk, checkpoint)
    same_history = disk.information_log_uuid == checkpoint.information_log_uuid
    if checkpoint_covers_disk and same_history:
        return checkpoint
    if disk_covers_checkpoint and not checkpoint.artifacts:
        raise conflict
    if disk_covers_checkpoint and not checkpoint_covers_disk and same_history:
        if _disk_only_adds_independent_documents(disk, checkpoint):
            return _merge_registries(disk, checkpoint)
        raise conflict
    if checkpoint_covers_disk or disk_covers_checkpoint or not same_history:
        return _merge_registries(disk, checkpoint)
    raise conflict


def _lock_exclusive(handle) -> None:
    try:
        import fcntl
    except ImportError:
        fcntl = None
    if fcntl is not None:
        fcntl.flock(handle.fileno(), fcntl.LOCK_EX)
        return
    try:
        import msvcrt
    except ImportError as error:
        raise MaterializationError(REGISTRY_PATH, "Workspace lock unavailable") from error
    handle.seek(0)
    msvcrt.locking(handle.fileno(), msvcrt.LK_LOCK, 1)


def _unlock(handle) -> None:
    try:
        import fcntl
    except ImportError:
        fcntl = None
    if fcntl is not None:
        fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
        return
    try:
        import msvcrt
    except ImportError:
        return
    handle.seek(0)
    msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)


def _local_workspace_root(backend: BackendProtocol) -> Path | None:
    cwd = getattr(backend, "cwd", None)
    if isinstance(cwd, str | Path):
        return Path(cwd)
    inner = getattr(backend, "_backend", None)
    if inner is None:
        return None
    inner_root = _local_workspace_root(inner)
    if inner_root is None:
        return None
    root = getattr(backend, "_root", None)
    if not root or str(root) in {"/workspace", "/workspace/"}:
        return inner_root
    text = str(root)
    prefix = "/workspace/"
    if text.startswith(prefix):
        return inner_root / text[len(prefix) :]
    return inner_root


def materialize(registry: ArtifactRegistry, backend: BackendProtocol) -> ArtifactRegistry:
    """Write snapshots, views, then publication envelope; never claim atomic CAS."""
    conflict = MaterializationError(REGISTRY_PATH, "Artifact registry conflict")
    root = _local_workspace_root(backend)
    handle = None
    if root is not None:
        if _lock_exclusive is None:
            raise MaterializationError(REGISTRY_PATH, "Workspace lock unavailable")
        lock_path = root / "plan" / ".artifact-registry.lock"
        lock_path.parent.mkdir(parents=True, exist_ok=True)
        handle = lock_path.open("a+b")
        try:
            _lock_exclusive(handle)
        except OSError as error:
            handle.close()
            raise MaterializationError(REGISTRY_PATH, "Workspace lock unavailable") from error
    try:
        for _ in range(8):
            disk = _load_registry(backend, registry)
            published = _publish(_reconcile_registry(registry, disk), backend, disk)
            changed = published != disk
            if changed:
                _commit_registry(backend, published.model_dump_json(indent=2).encode())
            after = _load_registry(backend, published)
            if after is not None and _registry_covers(after, published):
                # Also finish an interrupted acknowledgement on an unchanged retry.
                if after == published and _prepared(
                    backend, published.model_dump_json(indent=2).encode()
                ):
                    _upload(backend, _PENDING, b"done")
                return after
        raise conflict
    finally:
        if handle is not None:
            _unlock(handle)
            handle.close()


def _require_unique_publication_paths(registry: ArtifactRegistry) -> None:
    claimed: dict[str, str] = {}
    for artifact in registry.artifacts.values():
        if not artifact.revisions or artifact.draft.kind == ArtifactKind.INFO_ENTRY:
            continue
        owner = str(artifact.document_uuid)
        for path in (artifact.revisions[-1].relative_path, *artifact.aliases):
            previous = claimed.get(path)
            if previous is not None and previous != owner:
                raise MaterializationError(REGISTRY_PATH, "Artifact registry conflict")
            claimed[path] = owner


def _publish(
    registry: ArtifactRegistry, backend: BackendProtocol, disk: ArtifactRegistry | None
) -> ArtifactRegistry:
    confirmed = _checkpoint_publication_paths(disk) if disk is not None else set()
    _require_unique_publication_paths(registry)
    for artifact in registry.artifacts.values():
        for revision in artifact.revisions:
            path = f"plan/artifacts/{artifact.document_uuid}/{revision.revision:06}.json"
            content = revision.model_dump_json(indent=2).encode()
            _snapshot(backend, path, content, confirmed=path in confirmed)
        if artifact.revisions and artifact.draft.kind != ArtifactKind.INFO_ENTRY:
            revision = artifact.revisions[-1]
            _upload(backend, revision.relative_path, revision.markdown.encode())
            for alias in artifact.aliases:
                # Aliases are redirects, never another collectable finding.
                target = relpath(revision.relative_path, dirname(alias))
                _upload(backend, alias, f"Moved to [{artifact.label}]({target}).\n".encode())
    entries = tuple(
        InformationLogEntry(
            document_uuid=artifact.document_uuid,
            revision=artifact.revision,
            content_hash=artifact.revisions[-1].content_hash,
        )
        for artifact in sorted(registry.artifacts.values(), key=lambda item: item.number)
        if artifact.draft.kind == ArtifactKind.INFO_ENTRY and artifact.revisions
    )
    projection = None
    if entries:
        markdown = render_info_log(registry)
        projection = InformationLogProjection(
            document_uuid=registry.information_log_uuid,
            revision=sum(entry.revision for entry in entries),
            markdown=markdown,
            markdown_sha256=sha256(markdown.encode()).hexdigest(),
            entries=entries,
        )
        path = f"plan/artifacts/{projection.document_uuid}/{projection.revision:06}.json"
        _snapshot(
            backend,
            path,
            projection.model_dump_json(indent=2).encode(),
            confirmed=path in confirmed,
        )
        _upload(backend, INFO_PATH, markdown.encode())
    history = registry.information_log_history
    if registry.information_log is not None and all(
        prior.revision != registry.information_log.revision for prior in history
    ):
        history = (*history, registry.information_log)
    if projection is not None and all(prior.revision != projection.revision for prior in history):
        history = (*history, projection)
    result = registry.model_copy(
        update={
            "materialized": True,
            "information_log": projection,
            "information_log_history": history,
        },
        deep=True,
    )
    return result


def _commit_registry(backend: BackendProtocol, data: bytes) -> None:
    # Preserve a matching marker if another interruption occurs during retry.
    if not _prepared(backend, data):
        _upload(backend, _PENDING, _intent(data))
        if not _prepared(backend, data):
            raise MaterializationError(_PENDING, "Unconfirmed registry preparation")
    _upload(backend, REGISTRY_PATH, data)
