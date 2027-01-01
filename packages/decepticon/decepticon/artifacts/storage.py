"""Retryable filesystem projections; checkpoint remains the single-writer authority."""

import json
import sys
from dataclasses import dataclass
from hashlib import sha256
from pathlib import Path
from posixpath import dirname, relpath
from typing import IO, Final, override

from deepagents.backends.protocol import BackendProtocol

from .models import (
    Artifact,
    ArtifactKind,
    ArtifactRegistry,
    InformationLogEntry,
    InformationLogProjection,
)
from .render import INFO_PATH, render_info_log

REGISTRY_PATH: Final = "plan/artifact-registry.json"
_PUBLICATION_MARKERS: Final = (
    "plan/artifacts/",
    "findings/",
    "plan/hypotheses/",
    "plan/attack-plans/",
    "report/",
)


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
    if len(responses) != 1 or responses[0].error is not None:
        raise MaterializationError(path, str(responses))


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


def _snapshot(backend: BackendProtocol, path: str, content: bytes) -> None:
    try:
        responses = backend.download_files([path])
    except Exception as error:
        raise MaterializationError(path, str(error)) from error
    if len(responses) != 1:
        raise MaterializationError(path, "Missing download response")
    response = responses[0]
    if response.error == "file_not_found":
        _upload(backend, path, content)
        return
    if response.error is not None:
        raise MaterializationError(path, response.error)
    if response.content == content:
        return
    existing = response.content or b""
    if content.startswith(existing) and _snapshot_prefix_matches(existing, content):
        _upload(backend, path, content)
        return
    raise MaterializationError(path, "Immutable snapshot differs")


def _relative_publication_path(path: str) -> str | None:
    text = path.replace("\\", "/").lstrip("/")
    if text.startswith("workspace/"):
        text = text[len("workspace/") :]
    for marker in _PUBLICATION_MARKERS:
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
    return paths


def _glob_publication_files(backend: BackendProtocol, pattern: str, path: str) -> set[str]:
    glob = getattr(backend, "glob", None)
    if glob is None:
        raise MaterializationError(REGISTRY_PATH, "Cannot list existing artifacts")
    try:
        result = glob(pattern, path)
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


def _load_registry(backend: BackendProtocol, registry: ArtifactRegistry) -> ArtifactRegistry | None:
    try:
        responses = backend.download_files([REGISTRY_PATH])
    except Exception as error:
        raise MaterializationError(REGISTRY_PATH, "Cannot read existing registry") from error
    if len(responses) != 1:
        raise MaterializationError(REGISTRY_PATH, "Missing registry response")
    response = responses[0]
    if response.error == "file_not_found" or (response.error is None and not response.content):
        _require_unproven_registry_recovery(registry, backend)
        return None
    if response.error is not None or not response.content:
        raise MaterializationError(REGISTRY_PATH, "Cannot read existing registry")
    try:
        previous = ArtifactRegistry.model_validate_json(response.content)
    except ValueError:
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


def _registry_covers(newer: ArtifactRegistry, older: ArtifactRegistry) -> bool:
    for key, receipt in older.operations.items():
        if newer.operations.get(key) != receipt:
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
    return disk.model_copy(
        update={
            "artifacts": artifacts,
            "operations": operations,
            "next_numbers": next_numbers,
            "materialized": False,
        },
        deep=True,
    )


def _reconcile_registry(
    checkpoint: ArtifactRegistry, disk: ArtifactRegistry | None
) -> ArtifactRegistry:
    if disk is None:
        return checkpoint
    conflict = MaterializationError(REGISTRY_PATH, "Artifact registry conflict")
    checkpoint_covers_disk = _registry_covers(checkpoint, disk)
    disk_covers_checkpoint = _registry_covers(disk, checkpoint)
    same_history = disk.information_log_uuid == checkpoint.information_log_uuid
    same_documents = set(disk.artifacts) == set(checkpoint.artifacts)
    if checkpoint_covers_disk and same_history:
        return checkpoint
    if disk_covers_checkpoint and not checkpoint_covers_disk and same_history and same_documents:
        raise conflict
    if disk_covers_checkpoint and not checkpoint.artifacts:
        raise conflict
    if checkpoint_covers_disk or disk_covers_checkpoint or not same_history or not same_documents:
        return _merge_registries(disk, checkpoint)
    raise conflict


def _claimed_publication_paths(artifact: Artifact) -> tuple[str, ...]:
    if not artifact.revisions or artifact.draft.kind == ArtifactKind.INFO_ENTRY:
        return ()
    return (artifact.revisions[-1].relative_path, *artifact.aliases)


def _require_unique_publication_paths(registry: ArtifactRegistry) -> None:
    claimed: dict[str, str] = {}
    for key, artifact in registry.artifacts.items():
        for path in _claimed_publication_paths(artifact):
            owner = claimed.get(path)
            if owner is not None and owner != key:
                raise MaterializationError(REGISTRY_PATH, "Artifact registry conflict")
            claimed[path] = key


def _local_workspace_root(backend: BackendProtocol) -> Path | None:
    inner = getattr(backend, "_backend", None)
    root = getattr(backend, "_root", None)
    cwd = getattr(backend, "cwd", None)
    if inner is None:
        if isinstance(cwd, str | Path):
            return Path(cwd)
        return None
    inner_cwd = getattr(inner, "cwd", None)
    if isinstance(inner_cwd, str | Path):
        host = Path(inner_cwd)
        if getattr(inner, "virtual_mode", False) and isinstance(root, str):
            return host / root.lstrip("/")
        if not root or str(root) in {"/workspace", "/workspace/"}:
            return host
        text = str(root)
        prefix = "/workspace/"
        if text.startswith(prefix):
            return host / text[len(prefix) :]
        return host
    return _local_workspace_root(inner)


def _acquire_lock(handle: IO[bytes]) -> None:
    if sys.platform == "win32":
        import msvcrt

        handle.seek(0)
        msvcrt.locking(handle.fileno(), msvcrt.LK_LOCK, 1)
        return
    import fcntl

    fcntl.flock(handle.fileno(), fcntl.LOCK_EX)


def _release_lock(handle: IO[bytes]) -> None:
    if sys.platform == "win32":
        import msvcrt

        handle.seek(0)
        msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        return
    import fcntl

    fcntl.flock(handle.fileno(), fcntl.LOCK_UN)


def _open_workspace_lock(backend: BackendProtocol) -> IO[bytes] | None:
    root = _local_workspace_root(backend)
    if root is None:
        return None
    lock_path = root / "plan" / ".artifact-registry.lock"
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    handle = lock_path.open("a+b")
    if handle.seek(0, 2) == 0:
        handle.write(b"\0")
        handle.flush()
    _acquire_lock(handle)
    return handle


def materialize(registry: ArtifactRegistry, backend: BackendProtocol) -> ArtifactRegistry:
    """Write snapshots, views, then publication envelope; never claim atomic CAS."""
    conflict = MaterializationError(REGISTRY_PATH, "Artifact registry conflict")
    handle = _open_workspace_lock(backend)
    try:
        for _ in range(8):
            target = _reconcile_registry(registry, _load_registry(backend, registry))
            _require_unique_publication_paths(target)
            published = _publish(target, backend)
            after = _load_registry(backend, published)
            if after is not None and _registry_covers(after, published):
                return after
        raise conflict
    finally:
        if handle is not None:
            _release_lock(handle)
            handle.close()


def _publish(registry: ArtifactRegistry, backend: BackendProtocol) -> ArtifactRegistry:
    for artifact in registry.artifacts.values():
        for revision in artifact.revisions:
            path = f"plan/artifacts/{artifact.document_uuid}/{revision.revision:06}.json"
            content = revision.model_dump_json(indent=2).encode()
            _snapshot(backend, path, content)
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
        _snapshot(backend, path, projection.model_dump_json(indent=2).encode())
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
    _upload(backend, REGISTRY_PATH, result.model_dump_json(indent=2).encode())
    return result
