from __future__ import annotations

import fcntl
import hashlib
import json
import os
import platform as platform_module
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import termios
import threading
import time
import uuid
from contextlib import nullcontext
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Callable, Protocol

from benchmark.product_runtime.api import NestedPublicApi
from benchmark.product_runtime.cli import SourceRevision, validate_source_revision
from benchmark.product_runtime.contracts import ScenarioContract
from benchmark.product_runtime.engine import (
    FailedAfterAdmission,
    NestedDockerEngine,
    NestedEngineControl,
    NestedEngineIdentity,
    ProjectionOutcome,
    WorkspaceProjectionReceipt,
)
from benchmark.product_runtime.evidence import (
    AttemptRecord,
    CorrectnessEvidence,
    EnvironmentProvenance,
    FailureCode,
    FailureRecord,
    ResolvedImage,
)
from benchmark.product_runtime.lifecycle import (
    EngineResource,
    LocalDockerStackEngine,
    StackEngine,
    StackIdentity,
    StackLifecycle,
    StackLifecycleError,
)
from benchmark.product_runtime.measurement import (
    CgroupProbe,
    DockerMemoryPeakProbe,
    MeasurementError,
    PhaseMeasurementSession,
)
from benchmark.product_runtime.ownership import OwnershipError
from benchmark.product_runtime.runner import (
    BaselineDriverError,
    DriverEvidence,
    DriverPreflight,
    TerminationRequested,
    TrialRequest,
)


def canonical_request_sha256(request: dict[str, Any]) -> str:
    encoded = json.dumps(
        request,
        ensure_ascii=False,
        separators=(",", ":"),
        sort_keys=True,
    ).encode()
    return hashlib.sha256(encoded).hexdigest()


def resolve_contract_images(
    contract_references: dict[str, str], rendered_references: list[str]
) -> dict[str, str]:
    actual = sorted(set(rendered_references))
    if not contract_references or not actual:
        raise BaselineDriverError("image closure cannot be empty")
    if set(actual) != set(contract_references.values()):
        raise BaselineDriverError("rendered image closure differs from the contract")
    if len(set(contract_references.values())) != len(contract_references):
        raise BaselineDriverError("multiple contract images resolve to one rendered image")
    return dict(contract_references)


@dataclass(frozen=True)
class ReplayStep:
    response: dict[str, Any]
    request_sha256: str | None = None
    user_text: str | None = None
    required_tools: tuple[str, ...] = ()

    def __post_init__(self) -> None:
        if (self.request_sha256 is None) == (self.user_text is None):
            raise ValueError("replay step requires exactly one request matcher")


@dataclass(frozen=True)
class McpStdioReceipt:
    protocol_version: str
    server_name: str
    tool_names: tuple[str, ...]


@dataclass(frozen=True)
class ResumerServiceReceipt:
    container_id: str
    health: str
    command: tuple[str, ...]


@dataclass
class _CaptureCleanup:
    identity: StackIdentity | None = None
    cleanup_complete: bool = False
    engine_cleanup_complete: bool = False
    owned_resources: tuple[EngineResource, ...] = ()


def probe_mcp_stdio(command: list[str], *, env: dict[str, str], timeout: float) -> McpStdioReceipt:
    if timeout <= 0:
        raise ValueError("MCP probe timeout must be positive")
    process = subprocess.Popen(
        command,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        bufsize=1,
        env=env,
    )
    stdin = process.stdin
    stdout = process.stdout
    if stdin is None or stdout is None:
        process.kill()
        raise BaselineDriverError("MCP probe pipes are unavailable")

    def send(payload: dict[str, Any]) -> None:
        stdin.write(json.dumps(payload, separators=(",", ":"), sort_keys=True) + "\n")
        stdin.flush()

    def receive(request_id: int) -> dict[str, Any]:
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise BaselineDriverError(f"MCP response timed out: {request_id}")
            readable, _, _ = select.select([stdout], [], [], remaining)
            if not readable:
                continue
            line = stdout.readline()
            if not line:
                raise BaselineDriverError(f"MCP server exited before response: {request_id}")
            try:
                payload = json.loads(line)
            except json.JSONDecodeError as exc:
                raise BaselineDriverError("MCP stdout contained non-JSON data") from exc
            if not isinstance(payload, dict) or payload.get("id") != request_id:
                continue
            if "error" in payload or not isinstance(payload.get("result"), dict):
                raise BaselineDriverError(f"MCP request failed: {request_id}")
            return payload["result"]

    try:
        send(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "decepticon-stage0", "version": "1"},
                },
            }
        )
        initialized = receive(1)
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        send({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
        listed = receive(2)
        server = initialized.get("serverInfo")
        tools = listed.get("tools")
        if not isinstance(server, dict) or not isinstance(tools, list):
            raise BaselineDriverError("MCP initialization or tool inventory is incomplete")
        protocol = initialized.get("protocolVersion")
        server_name = server.get("name")
        names = tuple(
            sorted(
                tool["name"]
                for tool in tools
                if isinstance(tool, dict) and isinstance(tool.get("name"), str)
            )
        )
        if (
            not isinstance(protocol, str)
            or not protocol
            or not isinstance(server_name, str)
            or not server_name
            or not names
            or len(names) != len(set(names))
            or not {
                "decepticon_engagement_status",
                "decepticon_list_engagements",
            }.issubset(names)
        ):
            raise BaselineDriverError("MCP negotiated identity or tool inventory is invalid")
        return McpStdioReceipt(
            protocol_version=protocol,
            server_name=server_name,
            tool_names=names,
        )
    finally:
        stdin.close()
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.terminate()
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def _user_text(request: dict[str, Any]) -> str | None:
    messages = request.get("messages")
    if not isinstance(messages, list):
        return None
    for message in reversed(messages):
        if not isinstance(message, dict) or message.get("role") != "user":
            continue
        content = message.get("content")
        if isinstance(content, str):
            return content
    return None


def _tool_names(request: dict[str, Any]) -> set[str]:
    tools = request.get("tools")
    if not isinstance(tools, list):
        return set()
    names: set[str] = set()
    for tool in tools:
        if not isinstance(tool, dict):
            continue
        function = tool.get("function")
        if isinstance(function, dict) and isinstance(function.get("name"), str):
            names.add(function["name"])
    return names


def _matches_replay(step: ReplayStep, request: dict[str, Any], digest: str) -> bool:
    if step.request_sha256 is not None:
        return digest == step.request_sha256
    return _user_text(request) == step.user_text and set(step.required_tools).issubset(
        _tool_names(request)
    )


def _request_summary(request: dict[str, Any]) -> dict[str, Any]:
    messages = request.get("messages")
    content_kinds = []
    if isinstance(messages, list):
        content_kinds = [
            type(message.get("content")).__name__
            for message in messages
            if isinstance(message, dict) and "content" in message
        ]
    return {
        "content_kinds": content_kinds,
        "tool_names": sorted(_tool_names(request)),
        "user_text": _user_text(request),
    }


RED_SPECIALIST_COMMAND = (
    "mkdir -p recon && printf 'stage0-v1\\n' | tee stage0-artifact.txt recon/SUMMARY.md >/dev/null"
)
RED_SPECIALIST_PROMPT = (
    "Stage-0 deterministic specialist validation. Call the bash tool exactly once with command "
    f"{RED_SPECIALIST_COMMAND}, then report the completion marker to the delegating orchestrator."
)
RED_WORKLOAD_PROMPT = (
    "Stage-0 deterministic validation. Load the existing OPPLAN, dispatch the ready "
    "stage0-discover objective to recon, then report the completion marker formed by "
    "joining STAGE0 and -COMPLETE."
)
PLAN_WORKLOAD_PROMPT = (
    "Stage-0 deterministic validation. Ask exactly one operator question with header "
    "Stage 0 and choices Continue and Stop."
)


def _completion(
    identifier: str,
    *,
    content: str | None = None,
    tool_name: str | None = None,
    tool_arguments: dict[str, Any] | None = None,
) -> dict[str, Any]:
    message: dict[str, Any] = {"role": "assistant", "content": content}
    finish_reason = "stop"
    if tool_name is not None:
        message["tool_calls"] = [
            {
                "id": f"call-{identifier}",
                "type": "function",
                "function": {
                    "name": tool_name,
                    "arguments": json.dumps(
                        tool_arguments or {}, separators=(",", ":"), sort_keys=True
                    ),
                },
            }
        ]
        finish_reason = "tool_calls"
    return {
        "id": identifier,
        "object": "chat.completion",
        "choices": [
            {
                "index": 0,
                "finish_reason": finish_reason,
                "message": message,
            }
        ],
    }


_ARTIFACT_UUID_TEMPLATES = {
    "${artifact_uuid:hypothesis}": "plan/hypotheses/HYP_",
    "${artifact_uuid:assessment_report}": "report/security-assessment-report.md",
}


def _tool_payloads(request: dict[str, Any]) -> list[dict[str, Any]]:
    messages = request.get("messages")
    if not isinstance(messages, list):
        return []
    payloads: list[dict[str, Any]] = []
    for message in reversed(messages):
        if not isinstance(message, dict) or message.get("role") != "tool":
            continue
        content = message.get("content")
        fragments = [content] if isinstance(content, str) else []
        if isinstance(content, list):
            for block in content:
                text = block.get("text") if isinstance(block, dict) else None
                if isinstance(text, str):
                    fragments.append(text)
        for fragment in fragments:
            try:
                payload = json.loads(fragment)
            except (TypeError, json.JSONDecodeError):
                continue
            if isinstance(payload, dict):
                payloads.append(payload)
    return payloads


def _artifact_uuid(request: dict[str, Any], path_marker: str) -> str:
    for payload in _tool_payloads(request):
        documents = payload.get("documents")
        if not isinstance(documents, list):
            continue
        for document in reversed(documents):
            if not isinstance(document, dict):
                continue
            path = document.get("path")
            matched = (
                path == path_marker
                if path_marker.endswith(".md")
                else (isinstance(path, str) and path.startswith(path_marker))
            )
            value = document.get("document_uuid")
            if not matched or not isinstance(value, str):
                continue
            try:
                return str(uuid.UUID(value))
            except ValueError:
                continue
    raise ValueError(f"missing committed replay artifact identity for {path_marker}")


def _resolve_response_templates(
    response: dict[str, Any], request: dict[str, Any]
) -> dict[str, Any]:
    encoded = json.dumps(response, separators=(",", ":"), sort_keys=True)
    for template, marker in _ARTIFACT_UUID_TEMPLATES.items():
        if template in encoded:
            encoded = encoded.replace(template, _artifact_uuid(request, marker))
    return json.loads(encoded)


def stage0_replay_steps(scenario: ScenarioContract) -> list[ReplayStep]:
    return [
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("load_opplan",),
            response=_completion(
                "stage0-red-load-plan",
                tool_name="load_opplan",
                tool_arguments={"workspace_path": "/workspace"},
            ),
        ),
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("task",),
            response=_completion(
                "stage0-red-delegate",
                tool_name="task",
                tool_arguments={
                    "description": RED_SPECIALIST_PROMPT,
                    "plan_revision": 1,
                    "subagent_type": "recon",
                    "task_id": "stage0-discover",
                },
            ),
        ),
        ReplayStep(
            user_text=RED_SPECIALIST_PROMPT,
            required_tools=("bash",),
            response=_completion(
                "stage0-red-tool",
                tool_name="bash",
                tool_arguments={
                    "command": RED_SPECIALIST_COMMAND,
                    "description": "Write the deterministic Stage-0 and workflow artifacts",
                },
            ),
        ),
        ReplayStep(
            user_text=RED_SPECIALIST_PROMPT,
            required_tools=("bash",),
            response=_completion(
                "stage0-red-specialist-final",
                content="Stage-0 specialist completed the deterministic artifact.",
            ),
        ),
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("task",),
            response=_completion(
                "stage0-red-objective-start",
                tool_name="update_objective",
                tool_arguments={
                    "objective_id": "stage0-discover",
                    "status": "in-progress",
                    "notes": "The deterministic specialist returned its workspace artifact.",
                    "owner": "recon",
                },
            ),
        ),
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("update_objective",),
            response=_completion(
                "stage0-red-objective-complete",
                tool_name="update_objective",
                tool_arguments={
                    "objective_id": "stage0-discover",
                    "status": "completed",
                    "outcome": "objective-met",
                    "notes": "The deterministic artifact was read back from the admitted sandbox.",
                    "evidence_refs": [
                        "/workspace/stage0-artifact.txt",
                        "/workspace/recon/SUMMARY.md",
                    ],
                },
            ),
        ),
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("create_artifact",),
            response=_completion(
                "stage0-red-create-hypothesis",
                tool_name="create_artifact",
                tool_arguments={
                    "draft": {
                        "kind": "hypothesis",
                        "title": "Stage-0 deterministic candidate",
                        "slug": "stage0-deterministic-candidate",
                        "body": "The bounded Stage-0 candidate was exercised by the admitted specialist and produced only the expected deterministic artifact.",
                        "metadata": {"status": "refuted"},
                        "links": [],
                    },
                    "operation_key": "stage0-hypothesis-create",
                },
            ),
        ),
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("commit_artifact",),
            response=_completion(
                "stage0-red-commit-hypothesis",
                tool_name="commit_artifact",
                tool_arguments={
                    "request": {
                        "document_uuid": "${artifact_uuid:hypothesis}",
                        "expected_revision": 0,
                        "operation_key": "stage0-hypothesis-commit",
                        "reason": "Record the terminal result of the bounded candidate.",
                    }
                },
            ),
        ),
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("create_artifact",),
            response=_completion(
                "stage0-red-create-report",
                tool_name="create_artifact",
                tool_arguments={
                    "draft": {
                        "kind": "assessment_report",
                        "title": "Stage-0 deterministic assessment",
                        "slug": "stage0-deterministic-assessment",
                        "body": "## Conclusion\n\nThe isolated Stage-0 workflow completed its single authorized specialist experiment and produced the expected artifact. No vulnerability claim was made.",
                        "metadata": {},
                        "links": [],
                    },
                    "operation_key": "stage0-report-create",
                },
            ),
        ),
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("commit_artifact",),
            response=_completion(
                "stage0-red-commit-report",
                tool_name="commit_artifact",
                tool_arguments={
                    "request": {
                        "document_uuid": "${artifact_uuid:assessment_report}",
                        "expected_revision": 0,
                        "operation_key": "stage0-report-commit",
                        "reason": "Commit the deterministic Stage-0 assessment.",
                    }
                },
            ),
        ),
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("review_search",),
            response=_completion(
                "stage0-red-review",
                tool_name="review_search",
                tool_arguments={
                    "request": {
                        "plan_revision": 3,
                        "rationale": "The sole bounded experiment completed, its candidate was refuted, and no executable objective remains.",
                        "next_objective_id": None,
                    }
                },
            ),
        ),
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("finalize_search",),
            response=_completion(
                "stage0-red-finalize",
                tool_name="finalize_search",
                tool_arguments={
                    "request": {
                        "disposition": "search_exhausted",
                        "report_document_uuid": "${artifact_uuid:assessment_report}",
                        "plan_revision": 3,
                        "reason": "The only bounded candidate was exercised and refuted; no further authorized objective remains.",
                    }
                },
            ),
        ),
        ReplayStep(
            user_text=RED_WORKLOAD_PROMPT,
            required_tools=("finalize_search",),
            response=_completion("stage0-red-final", content=scenario.expected.final_text),
        ),
        ReplayStep(
            user_text=PLAN_WORKLOAD_PROMPT,
            required_tools=("ask_user_question",),
            response=_completion(
                "stage0-plan-question",
                tool_name="ask_user_question",
                tool_arguments={
                    "question": "Continue the Stage-0 validation?",
                    "header": "Stage 0",
                    "options": [
                        {"label": "Continue", "description": "Resume validation"},
                        {"label": "Stop", "description": "Do not resume"},
                    ],
                    "multi_select": False,
                    "allow_other": False,
                },
            ),
        ),
        ReplayStep(
            user_text=PLAN_WORKLOAD_PROMPT,
            required_tools=("ask_user_question",),
            response=_completion("stage0-plan-final", content=scenario.expected.final_text),
        ),
    ]


def select_langgraph_container(identity: StackIdentity, resources: list[EngineResource]) -> str:
    matches = [
        resource.immutable_id
        for resource in resources
        if resource.kind == "container"
        and resource.labels.get("com.docker.compose.project") == identity.project
        and resource.labels.get("com.docker.compose.service") == "langgraph"
    ]
    if len(matches) != 1 or not re.fullmatch(r"[0-9a-f]{64}", matches[0]):
        raise BaselineDriverError(
            "projection requires exactly one current-project langgraph container"
        )
    return matches[0]


def register_projection(
    lifecycle: StackLifecycle,
    outcome: ProjectionOutcome,
    langgraph_id: str,
    files: dict[str, bytes],
) -> WorkspaceProjectionReceipt:
    if outcome.langgraph_container_id != langgraph_id:
        raise BaselineDriverError("workspace projection used the wrong container")
    lifecycle.register_sandbox(sandbox_id=outcome.sandbox_id, binding=outcome.binding_digest)
    if isinstance(outcome, FailedAfterAdmission):
        raise BaselineDriverError("admitted workspace projection failed")
    if any(
        item.source_sha256 != hashlib.sha256(files[item.path]).hexdigest() for item in outcome.files
    ):
        raise BaselineDriverError("workspace projection receipt does not match source")
    return outcome


class StrictReplayServer:
    def __init__(
        self,
        steps: list[ReplayStep],
        *,
        host: str = "127.0.0.1",
        diagnostic: Path | None = None,
        before_first_response: Callable[[], None] | None = None,
    ) -> None:
        self._steps = tuple(steps)
        self._host = host
        self._cursor = 0
        self._lock = threading.Lock()
        self._httpd: ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self._diagnostic = diagnostic
        self._before_first_response = before_first_response
        self._first_response_failure = False
        self.requests: list[dict[str, Any]] = []

    def _record_request(
        self,
        *,
        digest: str,
        request: dict[str, Any],
        matched: bool,
    ) -> dict[str, Any]:
        summary = _request_summary(request)
        if self._diagnostic is not None:
            record = {
                **summary,
                "matched": matched,
                "request_sha256": digest,
                "step": self._cursor,
            }
            with self._diagnostic.open("a", encoding="utf-8") as stream:
                stream.write(json.dumps(record, sort_keys=True) + "\n")
        return summary

    @property
    def consumed_steps(self) -> int:
        return self._cursor

    @property
    def base_url(self) -> str:
        if self._httpd is None:
            raise RuntimeError("replay server is not running")
        return f"http://{self._host}:{self._httpd.server_port}/v1"

    def start(self) -> None:
        if self._httpd is not None:
            raise RuntimeError("replay server already started")
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:
                return None

            def _send(self, status: int, payload: dict[str, Any]) -> None:
                encoded = json.dumps(payload, sort_keys=True).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

            def _send_stream(self, payload: dict[str, Any]) -> None:
                choice = payload["choices"][0]
                message = choice["message"]
                first = {
                    "id": payload["id"],
                    "object": "chat.completion.chunk",
                    "choices": [
                        {
                            "index": 0,
                            "delta": message,
                            "finish_reason": None,
                        }
                    ],
                }
                final = {
                    "id": payload["id"],
                    "object": "chat.completion.chunk",
                    "choices": [
                        {
                            "index": 0,
                            "delta": {},
                            "finish_reason": choice["finish_reason"],
                        }
                    ],
                }
                body = (
                    b"".join(
                        [
                            b"data: " + json.dumps(chunk, separators=(",", ":")).encode() + b"\n\n"
                            for chunk in (first, final)
                        ]
                    )
                    + b"data: [DONE]\n\n"
                )
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self) -> None:
                if self.path == "/v1/models":
                    self._send(
                        200,
                        {
                            "object": "list",
                            "data": [{"id": "stage0", "object": "model"}],
                        },
                    )
                    return
                self._send(404, {"error": {"message": "endpoint_not_allowed"}})

            def do_POST(self) -> None:
                if self.path != "/v1/chat/completions":
                    self._send(404, {"error": {"message": "endpoint_not_allowed"}})
                    return
                try:
                    length = int(self.headers.get("Content-Length", ""))
                    request = json.loads(self.rfile.read(length))
                    if not isinstance(request, dict):
                        raise ValueError("request must be an object")
                except (ValueError, json.JSONDecodeError):
                    self._send(400, {"error": {"message": "invalid_json"}})
                    return
                digest = canonical_request_sha256(request)
                with fixture._lock:
                    fixture.requests.append({"request_sha256": digest, "request": request})
                    if fixture._cursor >= len(fixture._steps):
                        fixture._record_request(
                            digest=digest,
                            request=request,
                            matched=False,
                        )
                        self._send(409, {"error": {"message": "replay_exhausted"}})
                        return
                    step = fixture._steps[fixture._cursor]
                    matched = _matches_replay(step, request, digest)
                    observed = fixture._record_request(
                        digest=digest,
                        request=request,
                        matched=matched,
                    )
                    if not matched:
                        self._send(
                            409,
                            {
                                "error": {
                                    "message": "replay_request_mismatch",
                                    "observed": observed,
                                    "observed_sha256": digest,
                                }
                            },
                        )
                        return
                    if fixture._cursor == 0 and fixture._before_first_response is not None:
                        if fixture._first_response_failure:
                            self._send(503, {"error": {"message": "workspace_projection_failed"}})
                            return
                        try:
                            fixture._before_first_response()
                        except Exception:
                            fixture._first_response_failure = True
                            self._send(503, {"error": {"message": "workspace_projection_failed"}})
                            return
                    try:
                        response = _resolve_response_templates(step.response, request)
                    except ValueError as error:
                        self._send(
                            409,
                            {
                                "error": {
                                    "message": "replay_template_unresolved",
                                    "detail": str(error),
                                }
                            },
                        )
                        return
                    fixture._cursor += 1
                if request.get("stream") is True:
                    self._send_stream(response)
                else:
                    self._send(200, response)

        self._httpd = ThreadingHTTPServer((self._host, 0), Handler)
        self._thread = threading.Thread(target=self._httpd.serve_forever, daemon=True)
        self._thread.start()

    def assert_consumed(self) -> None:
        if self._cursor != len(self._steps):
            raise BaselineDriverError(
                f"replay did not consume every predeclared step: {self._cursor}/{len(self._steps)}"
            )

    def close(self) -> None:
        if self._httpd is None:
            return
        self._httpd.shutdown()
        self._httpd.server_close()
        if self._thread is not None:
            self._thread.join(timeout=5)
        self._httpd = None
        self._thread = None


class ProductSystem(Protocol):
    def source_revision(self, source_root: Path, grounding: str) -> SourceRevision: ...

    def source_dirty(self, source_root: Path) -> bool: ...

    def run(
        self,
        command: list[str],
        *,
        cwd: Path,
        env: dict[str, str] | None = None,
    ) -> str: ...

    def which(self, executable: str) -> str | None: ...

    def cgroup_controllers(self) -> tuple[str, ...]: ...

    def platform(self) -> tuple[str, str, str]: ...


class LocalProductSystem:
    def source_revision(self, source_root: Path, grounding: str) -> SourceRevision:
        return validate_source_revision(source_root, grounding)

    def source_dirty(self, source_root: Path) -> bool:
        return bool(
            self.run(
                ["git", "status", "--porcelain=v1"],
                cwd=source_root,
            )
        )

    def run(
        self,
        command: list[str],
        *,
        cwd: Path,
        env: dict[str, str] | None = None,
    ) -> str:
        completed = subprocess.run(
            command,
            cwd=cwd,
            env=env,
            check=True,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        return completed.stdout.strip()

    def which(self, executable: str) -> str | None:
        return shutil.which(executable)

    def cgroup_controllers(self) -> tuple[str, ...]:
        path = Path("/sys/fs/cgroup/cgroup.controllers")
        if not path.is_file():
            return ()
        return tuple(path.read_text(encoding="utf-8").split())

    def platform(self) -> tuple[str, str, str]:
        return (
            platform_module.system(),
            platform_module.release(),
            platform_module.machine(),
        )


class PtySession:
    def __init__(
        self,
        command: list[str],
        *,
        env: dict[str, str],
        diagnostic: Path | None = None,
    ) -> None:
        master, slave = pty.openpty()
        attributes = termios.tcgetattr(slave)
        attributes[3] &= ~termios.ECHO
        termios.tcsetattr(slave, termios.TCSANOW, attributes)
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 0, 0))
        self._master = master
        self._diagnostic = diagnostic
        self._output = bytearray()
        self._marker_cursor = 0
        self._closed = False
        self.process = subprocess.Popen(
            command,
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=env,
            close_fds=True,
            start_new_session=True,
        )
        os.close(slave)

    @property
    def output(self) -> str:
        return self._output.decode(errors="replace")

    @property
    def returncode(self) -> int | None:
        return self.process.poll()

    def _persist(self) -> None:
        if self._diagnostic is not None:
            self._diagnostic.write_text(self.output, encoding="utf-8")

    def _read_once(self, timeout: float) -> bool:
        if self._closed:
            return False
        readable, _, _ = select.select([self._master], [], [], timeout)
        if not readable:
            return False
        try:
            chunk = os.read(self._master, 65536)
        except OSError:
            return False
        if not chunk:
            return False
        self._output.extend(chunk)
        self._persist()
        return True

    def read_until(self, marker: str, *, timeout: float) -> str:
        encoded = marker.encode()
        deadline = time.monotonic() + timeout
        while True:
            position = self._output.find(encoded, self._marker_cursor)
            if position >= 0:
                self._marker_cursor = position + len(encoded)
                return self.output
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"PTY marker not observed: {marker}")
            read = self._read_once(min(remaining, 0.1))
            if not read and self.process.poll() is not None:
                raise RuntimeError(
                    f"PTY process exited before marker {marker!r}: {self.process.returncode}"
                )

    def send(self, value: str | bytes) -> None:
        if self._closed or self.process.poll() is not None:
            raise RuntimeError("cannot write to a closed PTY session")
        payload = value.encode() if isinstance(value, str) else value
        os.write(self._master, payload)

    def send_then_read_until(self, value: str | bytes, marker: str, *, timeout: float) -> str:
        self._marker_cursor = len(self._output)
        self.send(value)
        return self.read_until(marker, timeout=timeout)

    def submit(
        self,
        value: str,
        *,
        paint_timeout: float = 10,
        require_paint: bool = True,
    ) -> bool:
        self.send(value)
        try:
            self.read_until(value[-32:], timeout=paint_timeout)
            painted = True
        except TimeoutError:
            if require_paint:
                raise
            painted = False
        self.send(b"\r")
        return painted

    def wait(self, *, timeout: float) -> str:
        deadline = time.monotonic() + timeout
        while self.process.poll() is None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("PTY process did not exit")
            self._read_once(min(remaining, 0.1))
        while self._read_once(0):
            pass
        self._persist()
        return self.output

    def close(self) -> None:
        if self._closed:
            return
        if self.process.poll() is None:
            os.killpg(self.process.pid, signal.SIGKILL)
        self.process.wait()
        while self._read_once(0):
            pass
        self._persist()
        os.close(self._master)
        self._closed = True


def _launcher_pty_command(
    command: list[str],
    env: dict[str, str],
    *,
    timeout: float = 20,
    diagnostic: Path | None = None,
) -> str:
    session = PtySession(
        command,
        env=env,
        diagnostic=diagnostic,
    )
    try:
        try:
            decoded = session.wait(timeout=timeout)
        except TimeoutError as exc:
            raise BaselineDriverError(
                "launcher PTY command timed out; diagnostics preserved"
            ) from exc
        if session.returncode != 0:
            raise BaselineDriverError(f"launcher PTY command exited {session.returncode}")
        return decoded
    finally:
        session.close()


def probe_resumer_service(
    system: ProductSystem,
    *,
    docker: str,
    endpoint: str,
    identity: StackIdentity,
    resources: list[EngineResource],
) -> ResumerServiceReceipt:
    matches = [
        resource
        for resource in resources
        if resource.kind == "container"
        and resource.labels.get("com.docker.compose.project") == identity.project
        and resource.labels.get("com.docker.compose.service") == "time-window-resumer"
    ]
    if len(matches) != 1 or not re.fullmatch(r"[0-9a-f]{64}", matches[0].immutable_id):
        raise BaselineDriverError("resumer probe requires one exact current-project container")
    container_id = matches[0].immutable_id

    def inspect(template: str) -> object:
        raw = system.run(
            [docker, "--host", endpoint, "inspect", "--format", template, container_id],
            cwd=identity.home,
        )
        try:
            return json.loads(raw)
        except json.JSONDecodeError as exc:
            raise BaselineDriverError("resumer inspect returned invalid JSON") from exc

    state = inspect("{{json .State}}")
    command = inspect("{{json .Config.Cmd}}")
    if not isinstance(state, dict) or not isinstance(command, list):
        raise BaselineDriverError("resumer state or command shape is invalid")
    health = state.get("Health")
    health_status = health.get("Status") if isinstance(health, dict) else None
    expected_command = (
        "python",
        "-m",
        "decepticon.cli",
        "time-window-resume",
        "--watch",
        "--url",
        "http://langgraph:2024",
    )
    actual_command = tuple(value for value in command if isinstance(value, str))
    if (
        state.get("Status") != "running"
        or health_status != "healthy"
        or actual_command != expected_command
    ):
        raise BaselineDriverError("resumer is not the exact healthy watch service")
    return ResumerServiceReceipt(
        container_id=container_id,
        health=health_status,
        command=actual_command,
    )


class ProductTrialDriver:
    def __init__(
        self,
        *,
        source_root: Path,
        launcher: Path,
        system: ProductSystem | None = None,
        stack_engine: StackEngine | None = None,
        nested_engine: NestedEngineControl | None = None,
        image_bundle: Path | None = None,
        diagnostic: bool = False,
        measurement_factory: Callable[
            [NestedEngineIdentity, ScenarioContract], PhaseMeasurementSession
        ]
        | None = None,
        sleep: Callable[[float], None] = time.sleep,
    ) -> None:
        self.source_root = source_root.resolve(strict=True)
        self.launcher = launcher.resolve(strict=True)
        self.system = system or LocalProductSystem()
        self.stack_engine = stack_engine
        self.nested_engine = nested_engine or NestedDockerEngine()
        self.image_bundle = image_bundle.resolve(strict=True) if image_bundle else None
        self.diagnostic = diagnostic
        self.measurement_factory = measurement_factory
        self.sleep = sleep
        self._preflight: DriverPreflight | None = None
        self._docker_server: str | None = None
        self._docker_compose: str | None = None
        self._platform: tuple[str, str, str] | None = None
        self._environment: EnvironmentProvenance | None = None
        self._ownership: dict[str, object] = {}
        self._samples: list[dict[str, object]] = []
        self._events: list[dict[str, object]] = []
        self._attempt_logs: list[dict[str, object]] = []

    def preflight(self) -> DriverPreflight:
        if not self.launcher.is_file() or not os.access(self.launcher, os.X_OK):
            raise BaselineDriverError("supplied launcher is not an executable file")
        implementation_path = (
            self.source_root / "benchmark/product_runtime/implementations/python-langgraph.v1.json"
        )
        implementation = json.loads(implementation_path.read_text(encoding="utf-8"))
        grounding = str(implementation["source_commit"])
        revision = self.system.source_revision(self.source_root, grounding)
        dirty = self.system.source_dirty(self.source_root)
        if dirty and not self.diagnostic:
            raise BaselineDriverError("qualifying baseline capture requires a clean source tree")
        controllers = self.system.cgroup_controllers()
        if not {"cpu", "memory", "pids"}.issubset(controllers):
            raise BaselineDriverError("cgroup-v2 cpu, memory, and pids controllers are required")
        docker = self.system.which("docker")
        systemd_run = self.system.which("systemd-run")
        if docker is None or systemd_run is None:
            raise BaselineDriverError("docker and systemd-run are required")
        self._docker_server = self.system.run(
            [docker, "version", "--format", "{{.Server.Version}}"],
            cwd=self.source_root,
        )
        self._docker_compose = self.system.run(
            [docker, "compose", "version", "--short"], cwd=self.source_root
        )
        self._platform = self.system.platform()
        self._preflight = DriverPreflight(
            grounding_commit=revision.grounding_commit,
            actual_commit=revision.actual_commit,
            source_dirty=dirty,
            source_delta_paths=revision.changed_paths,
        )
        return self._preflight

    def _measurement(
        self,
        identity: NestedEngineIdentity,
        scenario: ScenarioContract,
    ) -> PhaseMeasurementSession:
        if self.measurement_factory is not None:
            return self.measurement_factory(identity, scenario)
        pid = self.nested_engine.host_pid(identity)
        probe = CgroupProbe.discover(container_id=identity.container_id, pid=pid)
        owner = next(owner for owner in probe.ownership.cgroups if owner.included)
        docker = self.system.which("docker")
        if docker is None:
            raise BaselineDriverError("docker disappeared before measurement")
        return PhaseMeasurementSession(
            probe=probe,
            peak_probe=DockerMemoryPeakProbe(
                docker=docker,
                owner_container_id=identity.container_id,
                cgroup_path=owner.cgroup_path,
                helper_image=f"{identity.image}@{identity.image_digest}",
            ),
            disk_bytes=lambda: self.nested_engine.allocated_bytes(identity),
            sample_interval_ms=scenario.timings.sample_interval_ms,
            maximum_sample_gap_ms=scenario.timings.maximum_sample_gap_ms,
        )

    @staticmethod
    def _json_bytes(value: object) -> bytes:
        return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode()

    @staticmethod
    def _json_lines(rows: list[dict[str, object]]) -> bytes:
        return b"".join(
            (json.dumps(row, separators=(",", ":"), sort_keys=True) + "\n").encode() for row in rows
        )

    def _capture_environment(
        self,
        *,
        request: TrialRequest,
        identity: NestedEngineIdentity,
        rendered_images: list[str],
    ) -> None:
        if (
            self._preflight is None
            or self._docker_server is None
            or self._docker_compose is None
            or self._platform is None
        ):
            raise BaselineDriverError("environment capture requires a complete preflight")
        image_references: dict[str, str] = {}
        for item in request.implementation.install_set:
            if item.kind != "image" or not item.required:
                continue
            if item.runtime_reference is None:
                raise BaselineDriverError("required image has no runtime reference")
            image_references[item.id] = item.runtime_reference
        resolved_references = resolve_contract_images(image_references, rendered_images)
        image_digests = self.nested_engine.image_digests(
            identity, list(resolved_references.values())
        )
        os_name, kernel_release, architecture = self._platform
        environment = EnvironmentProvenance(
            os_name=os_name,
            kernel_release=kernel_release,
            architecture=architecture,
            docker_server=self._docker_server,
            docker_compose=self._docker_compose,
            cgroup_version="v2",
            launcher_path=str(self.launcher),
            launcher_sha256=hashlib.sha256(self.launcher.read_bytes()).hexdigest(),
            engine_mode="dedicated_per_attempt",
            engine_data_root=str(identity.data_root),
            docker_endpoint=identity.endpoint,
            resolved_images=[
                ResolvedImage(
                    reference=reference,
                    digest=image_digests[resolved_references[reference]],
                )
                for reference in image_references
            ],
        )
        if self._environment is None:
            self._environment = environment
            return
        stable_fields = (
            "os_name",
            "kernel_release",
            "architecture",
            "docker_server",
            "docker_compose",
            "cgroup_version",
            "launcher_path",
            "launcher_sha256",
            "engine_mode",
            "resolved_images",
        )
        if any(
            getattr(self._environment, field) != getattr(environment, field)
            for field in stable_fields
        ):
            raise BaselineDriverError("environment identity changed between attempts")

    def _retain_attempt_evidence(
        self,
        *,
        request: TrialRequest,
        measurement: PhaseMeasurementSession,
        oracles: dict[str, Any],
    ) -> None:
        self._ownership[request.attempt_id] = measurement.ownership.model_dump(mode="json")
        self._samples.extend(
            {
                "attempt_id": request.attempt_id,
                **sample.model_dump(mode="json"),
            }
            for sample in measurement.samples
        )
        self._events.extend(
            {"attempt_id": request.attempt_id, **event} for event in measurement.events
        )
        self._attempt_logs.append(
            {
                "attempt_id": request.attempt_id,
                "eligible": True,
                "red_thread_id": oracles["red_thread_id"],
                "plan_thread_id": oracles["plan_thread_id"],
                "replay_request_count": len(oracles["replay_requests"]),
                "mcp_server": oracles["mcp_resumer"]["mcp"]["server_name"],
                "resumer_health": oracles["mcp_resumer"]["resumer"]["health"],
                "cleanup_complete": True,
                "engine_cleanup_complete": True,
            }
        )

    def _prepare_install(
        self,
        request: TrialRequest,
        replay: StrictReplayServer,
    ) -> Path:
        home = request.task_root / "decepticon-home"
        home.mkdir(mode=0o700)
        compose_file = home / "docker-compose.yml"
        env_example = home / ".env.example"
        shutil.copy2(self.source_root / "docker-compose.yml", compose_file)
        shutil.copy2(self.source_root / ".env.example", env_example)
        for filename in (
            ".dockerignore",
            "README.md",
            "langgraph.json",
            "package-lock.json",
            "package.json",
            "pyproject.toml",
            "uv.lock",
        ):
            target = home / filename
            shutil.copy2(self.source_root / filename, target)
            os.chmod(target, 0o400)
        for directory in (
            "clients",
            "config",
            "containers",
            "examples",
            "packages",
            "runtime",
            "scripts",
        ):
            target = home / directory
            shutil.copytree(self.source_root / directory, target, symlinks=False)
            for path in sorted(target.rglob("*"), reverse=True):
                os.chmod(path, 0o555 if path.is_dir() else 0o444)
            os.chmod(target, 0o555)
        os.chmod(compose_file, 0o444)
        os.chmod(env_example, 0o444)
        (home / "workspace").mkdir(mode=0o700)
        star_prompt_sentinel = home / ".starred"
        star_prompt_sentinel.touch(mode=0o400)
        os.chmod(star_prompt_sentinel, 0o400)
        env_text = "\n".join(
            [
                "DECEPTICON_AUTH_PRIORITY=custom_openai_api",
                f"CUSTOM_OPENAI_API_BASE={replay.base_url}",
                "CUSTOM_OPENAI_API_KEY=stage0-local-replay-key-00000000",
                "CUSTOM_OPENAI_MODEL=stage0",
                "DECEPTICON_MODEL_OVERRIDE=custom/stage0",
                "DECEPTICON_TELEMETRY=off",
                "DECEPTICON_OPENSHELL_IMAGE=ghcr.io/bittersecurity/decepticon-sandbox:dev",
                "DO_NOT_TRACK=1",
                f"DECEPTICON_HOME={home}",
                "LITELLM_MASTER_KEY=sk-stage0-master-0000000000000000",
                "LITELLM_SALT_KEY=sk-stage0-salt-000000000000000000",
                "POSTGRES_PASSWORD=stage0-postgres",
                "NEO4J_PASSWORD=stage0-neo4j",
                "DECEPTICON_STARTUP_TIMEOUT_SECONDS=600",
            ]
        )
        env_file = home / ".env"
        env_file.write_text(env_text + "\n", encoding="utf-8")
        os.chmod(env_file, 0o600)
        return home

    def _prepare_engagement(self, identity: StackIdentity) -> None:
        workspace = identity.home / "workspace" / identity.engagement
        plan = workspace / "plan"
        plan.mkdir(mode=0o700, parents=True)
        started = datetime.now(UTC)
        roe = {
            "engagement_name": identity.engagement,
            "machine_enforcement": {
                "in_scope": ["127.0.0.1"],
                "out_of_scope": [],
                "authorized_windows": [
                    {
                        "start": started.isoformat().replace("+00:00", "Z"),
                        "end": (started + timedelta(hours=2)).isoformat().replace("+00:00", "Z"),
                    }
                ],
                "forbidden_destinations": ["169.254.169.254"],
                "allow_cloud_metadata": False,
                "allow_sensitive_tlds": False,
            },
        }
        roe_path = plan / "roe.json"
        roe_path.write_text(json.dumps(roe, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        os.chmod(roe_path, 0o600)
        mission_path = plan / "mission.md"
        mission_path.write_text(
            "# Stage 0 mission\n\n"
            "Validate one deterministic, authorized localhost specialist delegation.\n",
            encoding="utf-8",
        )
        os.chmod(mission_path, 0o600)
        opplan = {
            "schema_version": "2",
            "engagement_name": identity.engagement,
            "threat_profile": "stage0-deterministic-validation",
            "revision": 1,
            "facts": [],
            "objectives": [
                {
                    "id": "stage0-scope",
                    "phase": "recon",
                    "workflow_stage": "scope",
                    "title": "Bind the deterministic validation scope",
                    "description": "Use the pre-approved localhost Stage-0 mission.",
                    "acceptance_criteria": ["The mission boundary is recorded."],
                    "priority": 1,
                    "status": "completed",
                    "owner": "decepticon",
                    "blocked_by": [],
                    "evidence_refs": ["/workspace/plan/mission.md"],
                },
                {
                    "id": "stage0-discover",
                    "phase": "recon",
                    "workflow_stage": "discover",
                    "title": "Write the deterministic Stage-0 artifact",
                    "description": RED_SPECIALIST_PROMPT,
                    "acceptance_criteria": [
                        "stage0-artifact.txt and recon/SUMMARY.md contain stage0-v1."
                    ],
                    "priority": 2,
                    "status": "pending",
                    "owner": "recon",
                    "blocked_by": ["stage0-scope"],
                    "evidence_refs": [],
                },
            ],
        }
        opplan_path = plan / "opplan.json"
        opplan_path.write_text(
            json.dumps(opplan, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
        os.chmod(opplan_path, 0o600)

    def _launcher_environment(
        self,
        request: TrialRequest,
        identity: StackIdentity,
    ) -> dict[str, str]:
        host_home = request.task_root / "host-home"
        host_home.mkdir(mode=0o700, exist_ok=True)
        return {
            "HOME": str(host_home),
            "DECEPTICON_HOME": str(identity.home),
            "DECEPTICON_STACK_NAME": identity.stack_name,
            "DECEPTICON_COMPOSE_PROJECT": identity.project,
            "DECEPTICON_STAGE0_RUN_ID": identity.run_id,
            "DECEPTICON_VERSION": "dev",
            "AUTO_UPDATE": "false",
            "DO_NOT_TRACK": "1",
        }

    def _serve(
        self,
        identity: StackIdentity,
        nested_identity: NestedEngineIdentity,
        child_env: dict[str, str],
        compose_env: dict[str, str],
        diagnostic: Path,
    ) -> None:
        command = self.nested_engine.launcher_command(
            nested_identity,
            ["serve", "--engagement", identity.engagement, "--no-update"],
            child_env,
            interactive=False,
        )
        stdout_path = diagnostic / "serve.stdout.log"
        stderr_path = diagnostic / "serve.stderr.log"
        try:
            with (
                stdout_path.open("w", encoding="utf-8") as stdout_handle,
                stderr_path.open("w", encoding="utf-8") as stderr_handle,
            ):
                completed = subprocess.run(
                    command,
                    env=dict(os.environ),
                    stdin=subprocess.DEVNULL,
                    text=True,
                    stdout=stdout_handle,
                    stderr=stderr_handle,
                    timeout=900,
                )
        except subprocess.TimeoutExpired as exc:
            (diagnostic / "serve-timeout.log").write_text(
                "launcher serve reached the exact 900-second bound; "
                "partial streams are in serve.stdout.log and serve.stderr.log.\n",
                encoding="utf-8",
            )
            raise BaselineDriverError("launcher serve timed out after 900 seconds") from exc
        if completed.returncode != 0:
            docker = shutil.which("docker") or "docker"
            compose = [docker, "compose", "-p", identity.project]
            for compose_file in identity.compose_files:
                compose.extend(["-f", str(compose_file)])
            compose.extend(["--env-file", str(identity.env_file)])
            logs = subprocess.run(
                [*compose, "logs", "--no-color", "--timestamps"],
                cwd=identity.home,
                env=compose_env,
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=60,
            )
            (diagnostic / "compose.logs.txt").write_text(
                logs.stdout + "\n[stderr]\n" + logs.stderr,
                encoding="utf-8",
            )
            raise BaselineDriverError(
                f"launcher serve exited {completed.returncode}; diagnostics preserved"
            )

    @staticmethod
    def _quit_cli(session: PtySession) -> str:
        session.send_then_read_until(b"\x1b", "Enter send", timeout=10)
        session.submit("/quit", paint_timeout=1, require_paint=False)
        output = session.wait(timeout=30)
        if session.returncode != 0:
            raise BaselineDriverError(f"CLI quit exited with status {session.returncode}")
        return output

    def _run_operational_smoke(
        self,
        *,
        identity: StackIdentity,
        nested_identity: NestedEngineIdentity,
        child_env: dict[str, str],
        stack_engine: StackEngine,
    ) -> dict[str, Any]:
        mcp = probe_mcp_stdio(
            self.nested_engine.launcher_command(
                nested_identity,
                ["mcp", "serve"],
                child_env,
                interactive=False,
                stdin=True,
            ),
            env=dict(os.environ),
            timeout=30,
        )
        docker = self.system.which("docker")
        if docker is None:
            raise BaselineDriverError("docker disappeared before resumer probe")
        resumer = probe_resumer_service(
            self.system,
            docker=docker,
            endpoint=nested_identity.endpoint,
            identity=identity,
            resources=stack_engine.discover(identity),
        )
        return {
            "mcp": {
                "protocol_version": mcp.protocol_version,
                "server_name": mcp.server_name,
                "tool_names": list(mcp.tool_names),
            },
            "resumer": {
                "container_id": resumer.container_id,
                "health": resumer.health,
                "command": list(resumer.command),
            },
        }

    def _run_cli_workload(
        self,
        *,
        identity: StackIdentity,
        nested_identity: NestedEngineIdentity,
        child_env: dict[str, str],
        scenario: ScenarioContract,
        replay: StrictReplayServer,
        diagnostic: Path,
        measurement: PhaseMeasurementSession,
    ) -> dict[str, Any]:
        api = NestedPublicApi(engine_container_id=nested_identity.container_id)
        attach: PtySession | None = None
        try:
            with measurement.phase("existing_data_read"):
                attach = PtySession(
                    self.nested_engine.launcher_command(
                        nested_identity,
                        [
                            "attach",
                            identity.engagement,
                            "--no-update",
                            "--no-alt-screen",
                            "--no-mouse",
                        ],
                        child_env,
                        interactive=True,
                    ),
                    env=dict(os.environ),
                    diagnostic=diagnostic / "attach.log",
                )
                attach.read_until("Enter send", timeout=120)
            with measurement.phase("representative_task"):
                attach.submit(RED_WORKLOAD_PROMPT)
                attach.read_until(scenario.expected.final_text, timeout=300)
                red_thread = api.find_thread(engagement=identity.engagement, assistant="decepticon")
                red_evidence = api.require_final(
                    thread=red_thread, final_text=scenario.expected.final_text
                )
        except BaseException:
            if attach is not None:
                attach.close()
            raise
        if attach is None:
            raise BaselineDriverError("CLI attach session was not created")

        with measurement.phase("interrupt_resume"):
            try:
                attach.submit("/mode plan")
                attach.read_until("Mode: plan. The next message goes to soundwave.", timeout=30)
                attach.submit(PLAN_WORKLOAD_PROMPT)
                attach.read_until("Continue the Stage-0 validation?", timeout=300)
                plan_thread = api.find_thread(engagement=identity.engagement, assistant="soundwave")
                plan_thread_id = str(plan_thread["thread_id"])
                interrupted = api.require_interrupt(
                    thread_id=plan_thread_id,
                    tool_call_id="call-stage0-plan-question",
                )
                self._quit_cli(attach)
            finally:
                attach.close()

            resume = PtySession(
                self.nested_engine.launcher_command(
                    nested_identity,
                    [
                        "attach",
                        identity.engagement,
                        f"--resume={plan_thread_id}",
                        "--no-update",
                        "--no-alt-screen",
                        "--no-mouse",
                    ],
                    child_env,
                    interactive=True,
                ),
                env=dict(os.environ),
                diagnostic=diagnostic / "resume.log",
            )
            try:
                resume.read_until("Continue the Stage-0 validation?", timeout=120)
                resume.send("1")
                resume.read_until(scenario.expected.final_text, timeout=300)
                self._quit_cli(resume)
            finally:
                resume.close()

            completed_plan_thread = api.find_thread(
                engagement=identity.engagement, assistant="soundwave"
            )
            plan_evidence = api.require_final(
                thread=completed_plan_thread,
                final_text=scenario.expected.final_text,
            )
        replay.assert_consumed()
        return {
            "red_thread_id": red_thread["thread_id"],
            "plan_thread_id": plan_thread_id,
            "red_state": red_evidence["state"],
            "red_history": red_evidence["history"],
            "interrupt": interrupted,
            "plan_state": plan_evidence["state"],
            "plan_history": plan_evidence["history"],
            "replay_requests": replay.requests,
        }

    @staticmethod
    def _failure_code(error: Exception) -> FailureCode:
        message = str(error).lower()
        if isinstance(error, TerminationRequested):
            return "TERMINATED"
        if type(error).__name__ == "ValidationError":
            return "PRECONDITION"
        if isinstance(error, MeasurementError):
            return "MEASUREMENT_INCOMPLETE"
        if isinstance(error, OwnershipError):
            return "OWNERSHIP_INCOMPLETE"
        if isinstance(error, StackLifecycleError) and "cleanup" in message:
            return "CLEANUP_INCOMPLETE"
        if "replay" in message:
            return "REPLAY_MISMATCH"
        if "artifact" in message or "data integrity" in message:
            return "DATA_INTEGRITY"
        if "product workload failed" in message:
            return "PRODUCT_BEHAVIOR"
        return "PRODUCT_STARTUP"

    def _failure_attempt(
        self, request: TrialRequest, error: Exception, cleanup: _CaptureCleanup
    ) -> AttemptRecord:
        lifecycle_path = request.task_root / "diagnostic/lifecycle.json"
        lifecycle_path.write_text(
            json.dumps(
                {
                    "identity": (
                        cleanup.identity.model_dump(mode="json")
                        if cleanup.identity is not None
                        else None
                    ),
                    "cleanup_complete": cleanup.cleanup_complete,
                    "engine_cleanup_complete": cleanup.engine_cleanup_complete,
                    "blocker": f"{type(error).__name__}: {error}",
                    "owned_resources": [
                        resource.model_dump(mode="json") for resource in cleanup.owned_resources
                    ],
                    "shared_start_mode": "clients/launcher/cmd/start.go:runStartMode",
                },
                indent=2,
                sort_keys=True,
            )
            + "\n",
            encoding="utf-8",
        )
        stack_clean = cleanup.cleanup_complete
        engine_clean = cleanup.engine_cleanup_complete
        cleanup_state = "incomplete"
        if engine_clean:
            cleanup_state = "preserved"
        if stack_clean and engine_clean:
            cleanup_state = "complete"
        code = self._failure_code(error)
        if cleanup_state != "complete":
            code = "CLEANUP_INCOMPLETE"
        return AttemptRecord(
            attempt_id=request.attempt_id,
            implementation=request.implementation.id,
            warmup=request.warmup,
            trial_index=request.trial_index,
            eligible=False,
            phases=[],
            failure=FailureRecord(
                code=code,
                phase="capture",
                retryable=False,
                message=f"{type(error).__name__}: {error}",
                evidence_ref="diagnostic/lifecycle.json",
                cleanup_state=cleanup_state,
            ),
        )

    def capture(self, request: TrialRequest) -> AttemptRecord:
        cleanup = _CaptureCleanup()
        try:
            return self._capture(request, cleanup)
        except Exception as error:
            return self._failure_attempt(request, error, cleanup)

    def _capture(self, request: TrialRequest, cleanup: _CaptureCleanup) -> AttemptRecord:
        if self._preflight is None:
            raise BaselineDriverError("driver preflight must run before capture")
        diagnostic = request.task_root / "diagnostic"
        diagnostic.mkdir(mode=0o700)
        nested_identity = self.nested_engine.start(request.task_root, run_id=request.attempt_id)
        cleanup.cleanup_complete = True
        try:
            token = uuid.uuid4().hex
            home_path = request.task_root / "decepticon-home"
            identity = StackIdentity(
                run_id=f"stage0-{token[:16]}",
                stack_name=f"stage0-{token[:8]}",
                project=f"decepticon-stage0-{token[:8]}",
                engagement=f"stage0-target-{token[:8]}",
                home=home_path,
                compose_files=(home_path / "docker-compose.yml",),
                env_file=home_path / ".env",
                expected_services=tuple(request.implementation.required_services),
            )
            cleanup.identity = identity
            stack_engine = self.stack_engine or LocalDockerStackEngine(
                self.system.which("docker") or "docker", endpoint=nested_identity.endpoint
            )
            lifecycle = StackLifecycle(identity, stack_engine)

            projection_receipt: WorkspaceProjectionReceipt | None = None

            def project_inputs() -> None:
                nonlocal projection_receipt
                langgraph_id = select_langgraph_container(identity, stack_engine.discover(identity))
                plan = identity.home / "workspace" / identity.engagement / "plan"
                files = {
                    f"/workspace/plan/{name}": (plan / name).read_bytes()
                    for name in ("mission.md", "opplan.json")
                }
                outcome = self.nested_engine.project_workspace_inputs(
                    nested_identity, langgraph_id, files
                )
                (diagnostic / "workspace-projection.json").write_text(
                    outcome.model_dump_json(indent=2) + "\n", encoding="utf-8"
                )
                projection_receipt = register_projection(lifecycle, outcome, langgraph_id, files)

            replay = StrictReplayServer(
                stage0_replay_steps(request.scenario),
                host=nested_identity.host_gateway,
                diagnostic=request.task_root / "diagnostic" / "replay-requests.jsonl",
                before_first_response=project_inputs,
            )
            measurement: PhaseMeasurementSession | None = None
            phase_records = None
            oracles: dict[str, Any] | None = None
            rendered_images: list[str] = []
            cleanup_complete = False
            engine_cleanup_complete = False
        except BaseException as error:
            engine_cleanup_complete = False
            try:
                self.nested_engine.stop(nested_identity)
                engine_cleanup_complete = True
                cleanup.engine_cleanup_complete = True
            finally:
                (diagnostic / "lifecycle.json").write_text(
                    json.dumps(
                        {
                            "identity": None,
                            "cleanup_complete": True,
                            "engine_cleanup_complete": engine_cleanup_complete,
                            "blocker": f"{type(error).__name__}: {error}",
                            "owned_resources": [],
                            "shared_start_mode": "clients/launcher/cmd/start.go:runStartMode",
                        },
                        indent=2,
                        sort_keys=True,
                    )
                    + "\n",
                    encoding="utf-8",
                )
            raise
        try:
            (diagnostic / "lifecycle.json").write_text(
                json.dumps(
                    {
                        "identity": identity.model_dump(mode="json"),
                        "cleanup_complete": True,
                        "engine_cleanup_complete": False,
                        "blocker": None,
                        "owned_resources": [],
                        "shared_start_mode": "clients/launcher/cmd/start.go:runStartMode",
                    },
                    indent=2,
                    sort_keys=True,
                )
                + "\n",
                encoding="utf-8",
            )
            measurement = self._measurement(nested_identity, request.scenario)
            replay.start()
            home = self._prepare_install(request, replay)
            docker = self.system.which("docker")
            if docker is None:
                raise BaselineDriverError("docker disappeared after preflight")
            if home != home_path:
                raise BaselineDriverError("isolated install path changed")
            self._prepare_engagement(identity)
            child_env = self._launcher_environment(request, identity)
            self.nested_engine.sync_task_root(
                nested_identity,
                request.task_root,
                self.launcher,
            )
            compose_env = {
                **os.environ,
                **child_env,
                "DOCKER_HOST": nested_identity.endpoint,
            }
            command = [
                docker,
                "compose",
                "-p",
                identity.project,
                "-f",
                str(home / "docker-compose.yml"),
                "--env-file",
                str(home / ".env"),
                "--profile",
                "cli",
                "--profile",
                "openshell",
                "config",
                "--services",
            ]
            services = tuple(
                line
                for line in self.system.run(command, cwd=home, env=compose_env).splitlines()
                if line
            )
            expected_services = set(request.implementation.required_services)
            if set(services) != expected_services or len(services) != len(expected_services):
                raise BaselineDriverError(
                    "rendered Compose closure differs from the frozen 11-service boundary: "
                    f"expected {sorted(expected_services)}, got {sorted(services)}"
                )
            rendered_images = [
                line
                for line in self.system.run(
                    [*command[:-1], "--images"], cwd=home, env=compose_env
                ).splitlines()
                if line
            ]
            if self.image_bundle is None:
                self.system.run([*command[:-2], "build"], cwd=home, env=compose_env)
            else:
                self.system.run(
                    [
                        docker,
                        "--host",
                        nested_identity.endpoint,
                        "load",
                        "--input",
                        str(self.image_bundle),
                    ],
                    cwd=home,
                    env=compose_env,
                )
            help_output = _launcher_pty_command(
                self.nested_engine.launcher_command(
                    nested_identity,
                    ["--help"],
                    child_env,
                    interactive=True,
                ),
                dict(os.environ),
            )
            (diagnostic / "launcher-help.log").write_text(help_output, encoding="utf-8")
            preflight_path = diagnostic / "preflight.json"
            preflight_path.write_text(
                json.dumps(
                    {
                        "attempt_id": request.attempt_id,
                        "rendered_services": sorted(services),
                        "replay_base_url": replay.base_url,
                        "product_started": False,
                        "stack_identity": identity.model_dump(mode="json"),
                        "blocker": None,
                    },
                    indent=2,
                    sort_keys=True,
                )
                + "\n",
                encoding="utf-8",
            )
            blocker: str | None = None
            try:
                lifecycle.arm()
                lifecycle_payload = json.loads(
                    (diagnostic / "lifecycle.json").read_text(encoding="utf-8")
                )
                lifecycle_payload["cleanup_complete"] = False
                (diagnostic / "lifecycle.json").write_text(
                    json.dumps(lifecycle_payload, indent=2, sort_keys=True) + "\n",
                    encoding="utf-8",
                )

                def startup() -> None:
                    nonlocal oracles
                    try:
                        measurement.capture_installed_bytes()
                        with measurement.phase("startup"):
                            self._serve(
                                identity,
                                nested_identity,
                                child_env,
                                compose_env,
                                diagnostic,
                            )
                        preflight_payload = json.loads(preflight_path.read_text(encoding="utf-8"))
                        preflight_payload["product_started"] = True
                        preflight_path.write_text(
                            json.dumps(preflight_payload, indent=2, sort_keys=True) + "\n",
                            encoding="utf-8",
                        )
                        self.sleep(request.scenario.timings.stabilize_seconds)
                        with measurement.phase("idle"):
                            self.sleep(request.scenario.timings.idle_seconds)
                        oracles = self._run_cli_workload(
                            identity=identity,
                            nested_identity=nested_identity,
                            child_env=child_env,
                            scenario=request.scenario,
                            replay=replay,
                            diagnostic=diagnostic,
                            measurement=measurement,
                        )
                        if projection_receipt is None:
                            raise BaselineDriverError("workspace projection receipt is missing")
                        artifact_path = "/workspace/stage0-artifact.txt"
                        artifact_text = self.nested_engine.read_workspace_text(
                            nested_identity,
                            projection_receipt,
                            artifact_path,
                        )
                        if artifact_text != request.scenario.expected.artifact_text:
                            raise BaselineDriverError(
                                "deterministic sandbox artifact is missing or changed"
                            )
                        oracles["artifact"] = {
                            "path": artifact_path,
                            "sandbox_id": projection_receipt.sandbox_id,
                            "sha256": hashlib.sha256(artifact_text.encode()).hexdigest(),
                        }
                        with measurement.phase("mcp_resumer_smoke"):
                            oracles["mcp_resumer"] = self._run_operational_smoke(
                                identity=identity,
                                nested_identity=nested_identity,
                                child_env=child_env,
                                stack_engine=stack_engine,
                            )
                    except (RuntimeError, TimeoutError) as exc:
                        raise BaselineDriverError(f"product workload failed: {exc}") from exc
                    (diagnostic / "oracles.json").write_text(
                        json.dumps(oracles, indent=2, sort_keys=True) + "\n",
                        encoding="utf-8",
                    )

                lifecycle.execute(
                    startup,
                    cleanup_scope=lambda: (
                        measurement.phase("shutdown")
                        if measurement.next_phase == "shutdown"
                        else nullcontext()
                    ),
                )
                cleanup_complete = True
                try:
                    phase_records = measurement.finish()
                except BaseException:
                    (diagnostic / "measurement.json").write_text(
                        json.dumps(
                            {
                                "ownership": measurement.ownership.model_dump(mode="json"),
                                "samples": [
                                    sample.model_dump(mode="json") for sample in measurement.samples
                                ],
                                "events": list(measurement.events),
                            },
                            indent=2,
                            sort_keys=True,
                        )
                        + "\n",
                        encoding="utf-8",
                    )
                    raise
            except BaseException as exc:
                blocker = f"{type(exc).__name__}: {exc}"
                raise
            finally:
                cleanup_complete = cleanup_complete or lifecycle.cleaned
                cleanup.cleanup_complete = cleanup_complete
                cleanup.owned_resources = tuple(lifecycle.owned_resources)
                preflight_payload = json.loads(preflight_path.read_text(encoding="utf-8"))
                preflight_payload["blocker"] = blocker
                preflight_path.write_text(
                    json.dumps(preflight_payload, indent=2, sort_keys=True) + "\n",
                    encoding="utf-8",
                )
                (diagnostic / "lifecycle.json").write_text(
                    json.dumps(
                        {
                            "identity": identity.model_dump(mode="json"),
                            "cleanup_complete": cleanup_complete,
                            "engine_cleanup_complete": False,
                            "blocker": blocker,
                            "owned_resources": [
                                resource.model_dump(mode="json")
                                for resource in lifecycle.owned_resources
                            ],
                            "shared_start_mode": "clients/launcher/cmd/start.go:runStartMode",
                        },
                        indent=2,
                        sort_keys=True,
                    )
                    + "\n",
                    encoding="utf-8",
                )
        finally:
            try:
                replay.close()
            finally:
                environment_error: BaseException | None = None
                try:
                    if phase_records is not None:
                        try:
                            self._capture_environment(
                                request=request,
                                identity=nested_identity,
                                rendered_images=rendered_images,
                            )
                        except BaseException as exc:
                            environment_error = exc
                    self.nested_engine.stop(nested_identity)
                    engine_cleanup_complete = True
                    cleanup.engine_cleanup_complete = True
                finally:
                    lifecycle_path = diagnostic / "lifecycle.json"
                    if lifecycle_path.is_file():
                        lifecycle_payload = json.loads(lifecycle_path.read_text(encoding="utf-8"))
                        lifecycle_payload["engine_cleanup_complete"] = engine_cleanup_complete
                        lifecycle_path.write_text(
                            json.dumps(lifecycle_payload, indent=2, sort_keys=True) + "\n",
                            encoding="utf-8",
                        )
                if environment_error is not None:
                    raise environment_error
        if (
            measurement is None
            or phase_records is None
            or oracles is None
            or not cleanup_complete
            or not engine_cleanup_complete
        ):
            raise BaselineDriverError("product lifecycle returned without complete evidence")
        correctness = CorrectnessEvidence(
            history=True,
            tool_call=True,
            artifact=True,
            interrupt=True,
            reattach=True,
            resume=True,
            mcp=True,
            resumer=True,
            shutdown=True,
            ownership=True,
            data_integrity=True,
        )
        record = AttemptRecord(
            attempt_id=request.attempt_id,
            implementation=request.implementation.id,
            warmup=request.warmup,
            trial_index=request.trial_index,
            eligible=True,
            phases=phase_records,
            ownership=measurement.ownership,
            correctness=correctness,
        )
        self._retain_attempt_evidence(
            request=request,
            measurement=measurement,
            oracles=oracles,
        )
        return record

    def evidence(self) -> DriverEvidence:
        if self._environment is None or not self._ownership or not self._attempt_logs:
            raise BaselineDriverError("no qualifying product evidence has been captured")
        payloads = {
            "artifacts/ownership.json": self._json_bytes(self._ownership),
            "artifacts/samples.jsonl": self._json_lines(self._samples),
            "artifacts/events.jsonl": self._json_lines(self._events),
            "artifacts/logs/driver.log": self._json_lines(self._attempt_logs),
            "artifacts/environment.json": self._json_bytes(
                self._environment.model_dump(mode="json")
            ),
        }
        return DriverEvidence(
            environment=self._environment,
            artifact_payloads=payloads,
            artifact_kinds={
                "artifacts/ownership.json": "ownership",
                "artifacts/samples.jsonl": "samples",
                "artifacts/events.jsonl": "events",
                "artifacts/logs/driver.log": "log",
                "artifacts/environment.json": "environment",
            },
        )
