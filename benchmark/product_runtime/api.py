from __future__ import annotations

import json
import re
import time
from typing import Any

from benchmark.product_runtime.engine import DockerCommand, LocalDockerCommand


class ProductApiError(RuntimeError):
    pass


class NestedPublicApi:
    def __init__(
        self,
        *,
        engine_container_id: str,
        port: int = 2024,
        docker: DockerCommand | None = None,
    ) -> None:
        if not re.fullmatch(r"[0-9a-f]{64}", engine_container_id):
            raise ProductApiError("nested engine container id is invalid")
        if not 1024 <= port <= 65535:
            raise ProductApiError("nested engine product port is invalid")
        self.engine_container_id = engine_container_id
        self.port = port
        self.docker = docker or LocalDockerCommand()

    def request(
        self,
        method: str,
        path: str,
        payload: dict[str, Any] | None = None,
    ) -> Any:
        if not path.startswith("/") or any(character.isspace() for character in path):
            raise ProductApiError("product API path is invalid")
        if method not in {"GET", "POST"} or (method == "GET") != (payload is None):
            raise ProductApiError("product API method and payload differ")
        command = [
            "docker",
            "exec",
            self.engine_container_id,
            "wget",
            "-qO-",
        ]
        if payload is not None:
            command.extend(
                [
                    "--header=Content-Type: application/json",
                    "--post-data=" + json.dumps(payload, separators=(",", ":"), sort_keys=True),
                ]
            )
        command.append(f"http://127.0.0.1:{self.port}{path}")
        try:
            output = self.docker.run(command)
            return json.loads(output)
        except (json.JSONDecodeError, TypeError, ValueError) as exc:
            raise ProductApiError(f"product API returned invalid JSON: {path}") from exc

    def find_thread(self, *, engagement: str, assistant: str) -> dict[str, Any]:
        response = self.request(
            "POST",
            "/threads/search",
            {
                "metadata": {
                    "engagement_name": engagement,
                    "assistantId": assistant,
                },
                "limit": 100,
                "offset": 0,
                "sort_by": "updated_at",
                "sort_order": "desc",
            },
        )
        if not isinstance(response, list):
            raise ProductApiError("thread search response is not a list")
        matching = [
            row
            for row in response
            if isinstance(row, dict)
            and isinstance(row.get("thread_id"), str)
            and isinstance(row.get("metadata"), dict)
            and row["metadata"].get("engagement_name") == engagement
            and row["metadata"].get("assistantId") == assistant
        ]
        if len(matching) != 1:
            raise ProductApiError(
                f"expected one {assistant} thread for engagement, got {len(matching)}"
            )
        return matching[0]

    def state(self, thread_id: str) -> dict[str, Any]:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}", thread_id):
            raise ProductApiError("thread id is invalid")
        response = self.request("GET", f"/threads/{thread_id}/state?subgraphs=false")
        if not isinstance(response, dict):
            raise ProductApiError("thread state response is not an object")
        return response

    def require_interrupt(
        self,
        *,
        thread_id: str,
        tool_call_id: str,
        timeout_seconds: float = 10,
        poll_interval: float = 0.1,
    ) -> dict[str, Any]:
        deadline = time.monotonic() + timeout_seconds
        while True:
            state = self.state(thread_id)
            checkpoint = state.get("checkpoint")
            durable = (
                isinstance(checkpoint, dict)
                and isinstance(checkpoint.get("checkpoint_id"), str)
                and bool(checkpoint["checkpoint_id"])
            )
            matches: list[dict[str, Any]] = []
            questions = 0
            tasks = state.get("tasks")
            if isinstance(tasks, list):
                for task in tasks:
                    if not isinstance(task, dict) or not isinstance(task.get("interrupts"), list):
                        continue
                    for interrupt in task["interrupts"]:
                        value = interrupt.get("value") if isinstance(interrupt, dict) else None
                        if not isinstance(value, dict) or value.get("type") != "ask_user_question":
                            continue
                        questions += 1
                        if value.get("id") == tool_call_id:
                            matches.append(value)
            if durable and len(matches) == 1:
                return state
            if durable and questions:
                raise ProductApiError("expected durable interrupt for exact tool call")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise ProductApiError("thread lacks a durable interrupted checkpoint")
            time.sleep(min(poll_interval, remaining))

    def history(self, thread_id: str) -> list[dict[str, Any]]:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}", thread_id):
            raise ProductApiError("thread id is invalid")
        response = self.request("POST", f"/threads/{thread_id}/history", {"limit": 100})
        if not isinstance(response, list) or not all(isinstance(row, dict) for row in response):
            raise ProductApiError("thread history response is not an object list")
        return response

    def require_final(
        self,
        *,
        thread: dict[str, Any],
        final_text: str,
    ) -> dict[str, Any]:
        thread_id = thread.get("thread_id")
        if not isinstance(thread_id, str):
            raise ProductApiError("thread identity is missing")
        if thread.get("status") not in {"idle", "completed"}:
            raise ProductApiError("thread did not return to an idle completed state")
        state = self.state(thread_id)
        history = self.history(thread_id)
        encoded_state = json.dumps(state, sort_keys=True)
        encoded_history = json.dumps(history, sort_keys=True)
        if final_text not in encoded_state or final_text not in encoded_history:
            raise ProductApiError("final sentinel is absent from state or history")
        return {"state": state, "history": history}
