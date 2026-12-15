from decepticon_sandbox.kernel.protocol import ImmutablePublishResponse
from deepagents.backends import CompositeBackend
from deepagents.backends.protocol import FileDownloadResponse, FileUploadResponse

from decepticon.middleware.filesystem import EngagementFilesystemBackend


class ArtifactFilesystemBackend(EngagementFilesystemBackend):
    @property
    def supports_immutable_snapshots(self) -> bool:
        # The admitted OpenShell workload has a local Linux filesystem.
        # The SaaS HTTP daemon may be backed by gcsfuse, which requires a
        # separate native GCS generation-precondition publisher.
        from decepticon.backends.openshell_sandbox import OpenShellSandbox

        backend = self._backend
        if isinstance(backend, CompositeBackend):
            if self._root is None or any(
                f"{self._root}/plan/artifacts/".startswith(prefix) for prefix in backend.routes
            ):
                return False
            backend = backend.default
        return isinstance(backend, OpenShellSandbox)

    def put_immutable(self, path: str, content: bytes) -> ImmutablePublishResponse:
        try:
            real = self._real("/workspace/" + path)
        except ValueError:
            return ImmutablePublishResponse(path, "invalid_path")
        backend = self._backend
        if isinstance(backend, CompositeBackend):
            if any(real.startswith(prefix) for prefix in backend.routes):
                return ImmutablePublishResponse(path, "unsupported")
            backend = backend.default
        publisher = getattr(backend, "put_immutable", None)
        if not callable(publisher):
            return ImmutablePublishResponse(path, "unsupported")
        try:
            response = publisher(real, content)
            if response.path != real or response.status not in {
                "created",
                "already_identical",
                "conflict",
                "invalid_path",
                "unsupported",
                "io_error",
            }:
                return ImmutablePublishResponse(path, "io_error")
        except Exception:
            return ImmutablePublishResponse(path, "io_error")
        return ImmutablePublishResponse(path, response.status)

    def upload_files(self, files: list[tuple[str, bytes]]) -> list[FileUploadResponse]:
        try:
            mapped = [(self._real("/workspace/" + path), content) for path, content in files]
        except ValueError:
            return [FileUploadResponse(path=path, error="invalid_path") for path, _ in files]
        responses = self._backend.upload_files(mapped)
        return [
            FileUploadResponse(path=files[index][0], error=result.error)
            for index, result in enumerate(responses)
        ]

    def download_files(self, paths: list[str]) -> list[FileDownloadResponse]:
        return super().download_files(["/workspace/" + path for path in paths])
