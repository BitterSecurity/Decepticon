from deepagents.backends.protocol import FileDownloadResponse, FileUploadResponse

from decepticon.middleware.filesystem import EngagementFilesystemBackend


class ArtifactFilesystemBackend(EngagementFilesystemBackend):
    def upload_files(self, files: list[tuple[str, bytes]]) -> list[FileUploadResponse]:
        try:
            mapped = [(self._real("/workspace/" + path), content) for path, content in files]
        except ValueError:
            return [FileUploadResponse(path=path, error="invalid_path") for path, _ in files]
        responses = self._backend.upload_files(mapped)
        if len(responses) != len(mapped) or any(
            response.path != expected
            for response, (expected, _) in zip(responses, mapped, strict=True)
        ):
            return [FileUploadResponse(path=path, error="invalid_response") for path, _ in files]
        return [
            FileUploadResponse(path=files[index][0], error=result.error)
            for index, result in enumerate(responses)
        ]

    def download_files(
        self, paths: list[str], *, max_bytes: int | None = None
    ) -> list[FileDownloadResponse]:
        responses = super().download_files(
            ["/workspace/" + path for path in paths], max_bytes=max_bytes
        )
        return [
            FileDownloadResponse(path=path, content=response.content, error=response.error)
            for path, response in zip(paths, responses, strict=True)
        ]
