"""FastAPI application for the sandbox HTTP daemon.

Wraps a `DaemonSandbox` (the `SandboxKernel` subclass that runs every
subprocess without the `docker exec <container>` prefix because the
daemon already lives *inside* the sandbox container) and exposes its
methods over HTTP. The wire surface mirrors the in-process surface 1:1:

  - `/execute`                  → BaseSandbox.execute
  - `/upload_files`             → BaseSandbox.upload_files
  - `/put_immutable`            → DaemonSandbox.put_immutable
  - `/download_files`           → BaseSandbox.download_files
  - `/execute_tmux`             → SandboxKernel.execute_tmux
  - `/start_background`         → SandboxKernel.start_background
  - `/poll_completion`          → SandboxKernel.poll_completion
  - `/kill_session`             → SandboxKernel.kill_session
  - `/read_session_log_diff`    → SandboxKernel.read_session_log_diff
  - `/reset_session_log_offset` → SandboxKernel.reset_session_log_offset
  - `/session_log_path`         → SandboxKernel.session_log_path

The agent's tmux session state lives inside this daemon process (via
the shared `TmuxSessionManager._initialized` + `DaemonSandbox._jobs`
class vars). `HTTPTransportSandbox` on the agent side just forwards calls; the
PS1 marker / size watchdog / auto-background semantics all happen here
where they always did, just no longer behind a docker socket.

Layering: the daemon imports only from `decepticon_sandbox.kernel.*` so
the sandbox container image ships zero agent-side transport code
(`backends/` package). See `sandbox_kernel/__init__.py` for the full
layering rationale.

Auth model
----------
`SANDBOX_TOKEN` env: when set, every request must carry
``Authorization: Bearer <token>``. When unset (typical dev), the
daemon answers any caller. Cloud Run multi-container sibling traffic
on loopback isn't routable from outside the service, so the token is
defence-in-depth rather than the primary authn mechanism — but it's
the right thing to ship as the default.
"""

from __future__ import annotations

import base64
import hmac
import logging
import os
import stat
from contextlib import asynccontextmanager
from typing import Annotated, AsyncIterator, Literal

from fastapi import Depends, FastAPI, Header, HTTPException, status
from pydantic import BaseModel, Field

from decepticon_sandbox.kernel.daemon import DaemonSandbox

log = logging.getLogger("decepticon_sandbox.server")
MAX_EXEC_STDIN_BYTES = 256 * 1024

# ── Wire models. Mirror the in-process types one-to-one so the daemon
# stays a thin transport layer over the canonical DockerSandbox API. ──


class ExecuteRequest(BaseModel):
    command: str
    timeout: int | None = None
    stdin_b64: str | None = None


class ExecuteResponseModel(BaseModel):
    output: str
    exit_code: int | None = None
    truncated: bool = False


class UploadFileEntry(BaseModel):
    path: str
    data_b64: str = Field(
        description="Base64-encoded file content. JSON wire format keeps "
        "the daemon trivial to debug with curl; the 33% overhead is a non-"
        "issue for plan files / scope artefacts (typically <50 KB).",
    )


class UploadFilesRequest(BaseModel):
    files: list[UploadFileEntry]


class FileResultModel(BaseModel):
    path: str
    error: str | None = None


class UploadFilesResponse(BaseModel):
    files: list[FileResultModel]


class ImmutablePublishRequest(BaseModel):
    path: str
    data_b64: str


class ImmutablePublishResponseModel(BaseModel):
    path: str
    status: Literal[
        "created", "already_identical", "conflict", "invalid_path", "unsupported", "io_error"
    ]


class DownloadFilesRequest(BaseModel):
    paths: list[str]


class DownloadResultModel(BaseModel):
    path: str
    data_b64: str | None = None
    error: str | None = None


class DownloadFilesResponse(BaseModel):
    files: list[DownloadResultModel]


class EvidenceReadRequest(BaseModel):
    path: str


class EvidenceReadResponse(BaseModel):
    path: str
    data_b64: str


_EVIDENCE_LIMIT = 1024 * 1024
_BROWSER_FRAME_LIMIT = 4 * 1024 * 1024
_EVIDENCE_ROOTS = ("findings/evidence/", "recon/evidence/", "exploit/evidence/", "evidence/")


def _read_bounded_evidence(relative: str, root: str = "/workspace", *,
                           allowed_roots: tuple[str, ...] = _EVIDENCE_ROOTS,
                           limit: int = _EVIDENCE_LIMIT) -> bytes:
    if (not relative or len(relative) > 1024 or not relative.startswith(allowed_roots)
            or any(part in ("", ".", "..") for part in relative.split("/"))
            or any(char in relative for char in "\\?#%:")
            or any(char.isspace() for char in relative)
            or any(ord(char) < 32 or ord(char) == 127 for char in relative)):
        raise ValueError("invalid evidence path")
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        parts = relative.split("/")
        for component in parts[:-1]:
            child = os.open(component, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW,
                            dir_fd=directory)
            os.close(directory)
            directory = child
        descriptor = os.open(parts[-1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
                             dir_fd=directory)
        try:
            if not stat.S_ISREG(os.fstat(descriptor).st_mode):
                raise ValueError("evidence is not a regular file")
            chunks = []
            size = 0
            while size <= limit:
                chunk = os.read(descriptor, min(65536, limit + 1 - size))
                if not chunk:
                    break
                chunks.append(chunk)
                size += len(chunk)
            if size > limit:
                raise ValueError("evidence is too large")
            return b"".join(chunks)
        finally:
            os.close(descriptor)
    finally:
        os.close(directory)


# ── tmux / background surface — wraps DockerSandbox.execute_tmux,
# start_background, poll_completion, etc. These are the methods the
# bash tool consumes, so once they're up the LLM-driven bash chain
# transparently works through HTTPTransportSandbox. ───────────────────────────


class ExecuteTmuxRequest(BaseModel):
    command: str = ""
    session: str = "main"
    timeout: int | None = None
    is_input: bool = False
    workspace_path: str | None = None


class ExecuteTmuxResponseModel(BaseModel):
    output: str


class ExecuteTmuxAsyncResponseModel(ExecuteTmuxResponseModel):
    background: bool = False


class StartBackgroundRequest(BaseModel):
    command: str
    session: str = "main"
    workspace_path: str | None = None


class SessionRequest(BaseModel):
    session: str = "main"
    workspace_path: str | None = None


class BackgroundJobModel(BaseModel):
    session: str
    key: str
    command: str
    initial_markers: int
    started_at: float
    workspace_path: str = "/workspace"
    status: str = "running"
    exit_code: int | None = None
    completed_at: float | None = None
    consumed: bool = False


class PollCompletionResponseModel(BaseModel):
    job: BackgroundJobModel | None = None


class SessionLogDiffResponseModel(BaseModel):
    diff: str


class SessionLogPathResponseModel(BaseModel):
    path: str


# ── Module-level singletons. These live for the daemon's lifetime; we
# don't recreate the backend per request because reusing the configured
# workspace + tmux session managers is the whole point. ──────────────


_backend: DaemonSandbox | None = None
_required_token: str | None = None


def _get_backend() -> DaemonSandbox:
    global _backend
    if _backend is None:
        workspace_path = os.environ.get("SANDBOX_ROOT_DIR", "/workspace")
        timeout = int(os.environ.get("SANDBOX_DEFAULT_TIMEOUT", "120"))
        # `container_name` is cosmetic for DaemonSandbox — it
        # never invokes `docker exec` — but the value still shows up
        # in tmux session names and `.id`, so make it informative.
        sandbox_name = os.environ.get("SANDBOX_CONTAINER_NAME", "local")
        _backend = DaemonSandbox(
            container_name=sandbox_name,
            default_timeout=timeout,
            workspace_path=workspace_path,
        )
    return _backend


def _verify_token(authorization: str | None) -> None:
    if _required_token is None:
        return
    if authorization is None or not authorization.startswith("Bearer "):
        raise HTTPException(
            status_code=status.HTTP_401_UNAUTHORIZED,
            detail="missing bearer token",
        )
    if not hmac.compare_digest(authorization[len("Bearer ") :], _required_token):
        raise HTTPException(
            status_code=status.HTTP_401_UNAUTHORIZED,
            detail="invalid token",
        )


# FastAPI dependency injection wrapper for the auth header. Single
# seam for swapping in OIDC / mTLS later without touching every route.
def auth(
    authorization: Annotated[str | None, Header()] = None,
) -> None:
    _verify_token(authorization)


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    global _required_token
    _required_token = os.environ.get("SANDBOX_TOKEN") or None

    # Zombie reaping is delegated to the container init process (tini),
    # enabled via ``init: true`` on the sandbox compose service. tini
    # runs as PID 1 and reaps the tmux server / bash grandchildren that
    # get reparented to it when their tmux parent exits.
    #
    # The daemon deliberately does NOT install a process-wide
    # ``waitpid(-1)`` SIGCHLD handler. Such a handler races with the
    # ``subprocess.run`` calls the daemon uses to run commands: it steals
    # their children, so ``Popen.wait`` hits ECHILD and CPython reports a
    # bogus exit code of 0, clobbering real non-zero exits. Letting
    # ``subprocess.run`` reap its own children — and tini reap the
    # reparented orphans — keeps exit codes correct.

    # Warm the backend so the first agent request doesn't pay the
    # init cost on its critical path.
    backend = _get_backend()
    # Reap tmux sockets/sessions left by a previously-killed daemon
    # process. A SIGKILL leaves them orphaned (their tmux servers
    # survive but no live manager tracks them); without this reap they
    # accumulate forever and can collide with new session names on the
    # next engagement attempt. Scoped to decepticon-named sockets
    # only — see SandboxKernel.reap_orphaned_tmux_sessions docstring.
    try:
        reaped = backend.reap_orphaned_tmux_sessions()
        if reaped:
            log.info("startup: reaped %d orphan tmux session(s)", reaped)
    except Exception:
        log.exception("startup: reap_orphaned_tmux_sessions raised")
    yield
    # Shutdown: kill every tmux session we ever handed out so the tmux
    # servers don't outlive the daemon and leave bash zombies behind.
    try:
        backend = _get_backend()
        killed = backend.kill_all_sessions()
        if killed:
            log.info("shutdown: killed %d tmux session(s)", killed)
    except Exception:
        log.exception("shutdown: kill_all_sessions raised")


app = FastAPI(
    title="Decepticon sandbox daemon",
    summary="HTTP transport for the DaemonSandbox surface. Pairs with HTTPTransportSandbox.",
    lifespan=lifespan,
)


# ── Liveness ──────────────────────────────────────────────────────────


@app.get("/healthz")
def healthz() -> dict[str, str | int]:
    """Cheap liveness probe. Cloud Run / Kubernetes startup probes
    should target this — it doesn't touch the backend so it stays
    green even during a long-running command."""
    result: dict[str, str | int] = {"status": "ok"}
    if os.environ.get("DECEPTICON_MANAGED_SESSION") == "1":
        from decepticon_sandbox.server.managed_start import process_identity

        result.update(pid=os.getpid(), start=process_identity(os.getpid()) or "")
    return result


# ── BaseSandbox surface ───────────────────────────────────────────────


@app.post("/execute", response_model=ExecuteResponseModel)
def execute(
    req: ExecuteRequest,
    _: Annotated[None, Depends(auth)],
) -> ExecuteResponseModel:
    backend = _get_backend()
    if req.stdin_b64 is None:
        result = backend.execute(req.command, timeout=req.timeout)
    else:
        try:
            stdin_bytes = base64.b64decode(req.stdin_b64, validate=True)
            if len(stdin_bytes) > MAX_EXEC_STDIN_BYTES:
                raise HTTPException(status_code=413, detail="stdin_b64 is too large")
            stdin = stdin_bytes.decode("utf-8")
        except (ValueError, UnicodeDecodeError) as exc:
            raise HTTPException(status_code=422, detail="invalid UTF-8 stdin_b64") from exc
        result = backend.execute(req.command, timeout=req.timeout, stdin=stdin)
    return ExecuteResponseModel(
        output=result.output,
        exit_code=result.exit_code,
        truncated=result.truncated,
    )


@app.post("/upload_files", response_model=UploadFilesResponse)
def upload_files(
    req: UploadFilesRequest,
    _: Annotated[None, Depends(auth)],
) -> UploadFilesResponse:
    backend = _get_backend()
    decoded = [(f.path, base64.b64decode(f.data_b64)) for f in req.files]
    results = backend.upload_files(decoded)
    return UploadFilesResponse(
        files=[FileResultModel(path=r.path, error=r.error) for r in results],
    )


@app.post("/put_immutable", response_model=ImmutablePublishResponseModel)
def put_immutable(
    req: ImmutablePublishRequest,
    _: Annotated[None, Depends(auth)],
) -> ImmutablePublishResponseModel:
    try:
        content = base64.b64decode(req.data_b64, validate=True)
    except ValueError as exc:
        raise HTTPException(status_code=422, detail="invalid immutable content") from exc
    result = _get_backend().put_immutable(req.path, content)
    return ImmutablePublishResponseModel(path=result.path, status=result.status)


@app.post("/download_files", response_model=DownloadFilesResponse)
def download_files(
    req: DownloadFilesRequest,
    _: Annotated[None, Depends(auth)],
) -> DownloadFilesResponse:
    backend = _get_backend()
    results = backend.download_files(req.paths)
    return DownloadFilesResponse(
        files=[
            DownloadResultModel(
                path=r.path,
                data_b64=(
                    base64.b64encode(r.content).decode("ascii") if r.content is not None else None
                ),
                error=r.error,
            )
            for r in results
        ],
    )


@app.post("/read_evidence", response_model=EvidenceReadResponse)
def read_evidence(
    req: EvidenceReadRequest,
    _: Annotated[None, Depends(auth)],
) -> EvidenceReadResponse:
    try:
        content = _read_bounded_evidence(req.path)
    except (OSError, ValueError) as exc:
        raise HTTPException(status_code=422, detail="invalid evidence file") from exc
    return EvidenceReadResponse(path=req.path, data_b64=base64.b64encode(content).decode("ascii"))


@app.post("/read_browser_frame", response_model=EvidenceReadResponse)
def read_browser_frame(
    req: EvidenceReadRequest,
    _: Annotated[None, Depends(auth)],
) -> EvidenceReadResponse:
    try:
        content = _read_bounded_evidence(req.path, allowed_roots=("evidence/browser/",),
                                         limit=_BROWSER_FRAME_LIMIT)
    except (OSError, ValueError) as exc:
        raise HTTPException(status_code=422, detail="invalid browser frame") from exc
    return EvidenceReadResponse(path=req.path, data_b64=base64.b64encode(content).decode("ascii"))


# ── tmux / background surface ─────────────────────────────────────────


@app.post("/execute_tmux", response_model=ExecuteTmuxResponseModel)
def execute_tmux(
    req: ExecuteTmuxRequest,
    _: Annotated[None, Depends(auth)],
) -> ExecuteTmuxResponseModel:
    backend = _get_backend()
    output = backend.execute_tmux(
        command=req.command,
        session=req.session,
        timeout=req.timeout,
        is_input=req.is_input,
        workspace_path=req.workspace_path,
    )
    return ExecuteTmuxResponseModel(output=output)


@app.post("/execute_tmux_async", response_model=ExecuteTmuxAsyncResponseModel)
async def execute_tmux_async(
    req: ExecuteTmuxRequest,
    _: Annotated[None, Depends(auth)],
) -> ExecuteTmuxAsyncResponseModel:
    """Use the canonical async waiter so auto-background jobs are registered."""
    backend = _get_backend()
    output = await backend.execute_tmux_async(
        command=req.command,
        session=req.session,
        timeout=req.timeout,
        is_input=req.is_input,
        workspace_path=req.workspace_path,
    )
    effective_workspace = backend._normalize_workspace_path(
        req.workspace_path or backend._workspace_path
    )
    job = backend._jobs.get(req.session, key=backend._manager_key(req.session, effective_workspace))
    return ExecuteTmuxAsyncResponseModel(
        output=output,
        background=output.startswith("[AUTO-BACKGROUND]")
        and job is not None
        and job.status == "running",
    )


@app.post("/start_background", response_model=dict)
def start_background(
    req: StartBackgroundRequest,
    _: Annotated[None, Depends(auth)],
) -> dict:
    backend = _get_backend()
    backend.start_background(
        command=req.command,
        session=req.session,
        workspace_path=req.workspace_path,
    )
    return {"status": "ok"}


@app.post("/poll_completion", response_model=PollCompletionResponseModel)
def poll_completion(
    req: SessionRequest,
    _: Annotated[None, Depends(auth)],
) -> PollCompletionResponseModel:
    backend = _get_backend()
    job = backend.poll_completion(
        session=req.session,
        workspace_path=req.workspace_path,
    )
    if job is None:
        return PollCompletionResponseModel(job=None)
    # Field-by-field copy rather than asdict so a future BackgroundJob
    # extension doesn't silently leak fields the wire shape isn't
    # ready for.
    return PollCompletionResponseModel(
        job=BackgroundJobModel(
            session=job.session,
            key=job.key,
            command=job.command,
            initial_markers=job.initial_markers,
            started_at=job.started_at,
            workspace_path=job.workspace_path,
            status=job.status,
            exit_code=job.exit_code,
            completed_at=job.completed_at,
            consumed=job.consumed,
        ),
    )


@app.post("/kill_session", response_model=dict)
def kill_session(
    req: SessionRequest,
    _: Annotated[None, Depends(auth)],
) -> dict:
    backend = _get_backend()
    backend.kill_session(
        session=req.session,
        workspace_path=req.workspace_path,
    )
    return {"status": "ok"}


@app.post("/read_session_log_diff", response_model=SessionLogDiffResponseModel)
def read_session_log_diff(
    req: SessionRequest,
    _: Annotated[None, Depends(auth)],
) -> SessionLogDiffResponseModel:
    backend = _get_backend()
    diff = backend.read_session_log_diff(
        session=req.session,
        workspace_path=req.workspace_path,
    )
    return SessionLogDiffResponseModel(diff=diff)


@app.post("/reset_session_log_offset", response_model=dict)
def reset_session_log_offset(
    req: SessionRequest,
    _: Annotated[None, Depends(auth)],
) -> dict:
    backend = _get_backend()
    backend.reset_session_log_offset(
        session=req.session,
        workspace_path=req.workspace_path,
    )
    return {"status": "ok"}


@app.post("/session_log_path", response_model=SessionLogPathResponseModel)
def session_log_path(
    req: SessionRequest,
    _: Annotated[None, Depends(auth)],
) -> SessionLogPathResponseModel:
    backend = _get_backend()
    path = backend.session_log_path(
        session=req.session,
        workspace_path=req.workspace_path,
    )
    return SessionLogPathResponseModel(path=path)
