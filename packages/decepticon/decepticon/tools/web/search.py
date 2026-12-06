"""``web_search`` / ``web_fetch`` agent tools — management-side wrappers.

The management process invokes the web engine in a dedicated OpenShell sandbox.
Its public-web policy is separate from the engagement command sandbox's RoE.

Tool output is quarantined via ``UNTRUSTED_TOOL_NAMES`` (open-web content is
attacker-influenceable). See ADR-0010.
"""

from __future__ import annotations

import asyncio
import json
from typing import Any

from langchain_core.runnables import RunnableConfig
from langchain_core.tools import tool

from decepticon.backends.openshell_web import execute_public_web
from decepticon.tools.bash.bash import _workspace_path_from_config

_FETCH_TIMEOUT = 90
_SEARCH_TIMEOUT = 60


def _extract_json(output: str) -> dict[str, Any] | None:
    """Pull the engine's JSON envelope out of combined stdout/stderr.

    The engine prints exactly one JSON object (last line); importing the parent
    package emits log noise around it, so scan from the end for the first line
    that parses as a JSON object.
    """
    if not output:
        return None
    text = output.strip()
    try:
        obj = json.loads(text)
        if isinstance(obj, dict):
            return obj
    except (json.JSONDecodeError, ValueError):
        pass  # not a bare JSON blob (log noise around it) — fall through to the line scan
    for line in reversed(text.splitlines()):
        line = line.strip()
        if not (line.startswith("{") and line.endswith("}")):
            continue
        try:
            obj = json.loads(line)
        except (json.JSONDecodeError, ValueError):
            continue
        if isinstance(obj, dict):
            return obj
    return None


async def _dispatch(
    argv: list[str], *, timeout: int, config: RunnableConfig | None = None
) -> tuple[dict[str, Any] | None, str]:
    """Run a fixed web command in the public-web sandbox."""
    try:
        output = await asyncio.to_thread(
            execute_public_web,
            argv,
            workspace_path=_workspace_path_from_config(config),
            timeout=timeout,
        )
    except Exception as exc:  # noqa: BLE001 - surface transport errors to the agent
        return None, f"[ERROR] public web sandbox failed: {type(exc).__name__}: {exc}"
    return _extract_json(output), output


def _truncate(text: str, limit: int = 12_000) -> str:
    return text if len(text) <= limit else text[:limit] + "\n…[truncated]"


@tool
async def web_fetch(
    url: str,
    selector: str = "",
    device: str = "auto",
    config: RunnableConfig | None = None,
) -> str:
    """Fetch a public URL with a validated HTTP route grid.

    Runs the sandbox-side open-web engine: a curl-impersonation grid that only
    declares success after a 4-layer validation (an HTTP 200 challenge page is
    NOT success). The public web sandbox does not run browser or yt-dlp fallback,
    so JavaScript-only pages and YouTube metadata may be unavailable. Public
    HTTP(S) pages are independent of engagement RoE; private destinations are
    refused by the web sandbox policy.

    Args:
        url: Absolute public http(s) URL to fetch.
        selector: Optional CSS selector that proves the real content loaded
            (e.g. "article", "#main"). Strongly recommended — without it a 200
            with a tiny/challenge body is treated as suspect.
        device: "auto" | "desktop" | "mobile".
    """
    parts = ["fetch", url]
    if selector:
        parts += ["--selector", selector]
    if device in ("desktop", "mobile"):
        parts += ["--device", device]
    data, raw = await _dispatch(parts, timeout=_FETCH_TIMEOUT, config=config)
    if data is None:
        return raw or "[ERROR] web_fetch: no parseable result from engine"

    verdict = data.get("verdict", "unknown")
    if not data.get("ok"):
        # Surface the engine's failure gate so the agent applies the
        # "a give-up is not exhaustion" discipline (see the open-web skill):
        # only a TERMINAL stop_reason (auth_required / not_found / paywall) is a
        # real wall — everything else (challenge, blocked, rate_limited, a
        # non-exhausted grid) can still be retried. The public web sandbox has
        # no browser tier, and its result does not imply a browser retry.
        stop = data.get("stop_reason", "")
        exhausted = data.get("grid_exhausted", False)
        msg = [
            f"[web_fetch FAILED] verdict={verdict} url={data.get('final_url', url)} "
            f"stop_reason={stop} grid_exhausted={exhausted}",
            data.get("summary", ""),
        ]
        safety_refused = stop in {
            "ssrf_blocked",
            "ssrf_redirect_blocked",
        } or any(
            str(detail).startswith(
                (
                    "ssrf_blocked:",
                    "ssrf_redirect_blocked:",
                )
            )
            for attempt in (data.get("trace") or [])
            if isinstance(attempt, dict) and attempt.get("executor") != "scope_gate"
            for detail in (attempt.get("error", ""), *(attempt.get("reasons") or []))
        )
        if safety_refused:
            msg.append("Safety policy refused this destination. Check the URL before continuing.")
        elif stop in ("auth_required", "not_found"):
            msg.append(
                "TERMINAL (login/paywall/404) — record it and move on; retrying will not help."
            )
        else:
            msg.append(
                "NOT a terminal wall — escalation remains. Retry with "
                'device="mobile" and/or a success `selector`; on rate-limit back '
                "off then retry. Do NOT treat the page as unreadable until "
                "stop_reason is terminal."
            )
        return "\n".join(s for s in msg if s)
    content = data.get("content", "")
    note = ""
    if data.get("content_truncated"):
        note = "\n[content truncated in the web tool result]"
    return (
        f"[web_fetch OK] verdict={verdict} final_url={data.get('final_url', url)} "
        f"bytes={data.get('content_length', len(content))}\n\n"
        f"{_truncate(content)}{note}"
    )


@tool
async def web_search(
    query: str,
    provider: str = "duckduckgo",
    config: RunnableConfig | None = None,
) -> str:
    """Keyword web search via an allowlisted provider (OSINT).

    Returns ranked result URLs + titles + snippets. The provider set is closed
    (allowlisted); the query is audited. Use this to discover URLs, then
    ``web_fetch`` to read a public page.

    Args:
        query: Search keywords.
        provider: Allowlisted provider id (default "duckduckgo").
    """
    parts = [
        "search",
        query,
        "--provider",
        provider,
    ]
    data, raw = await _dispatch(parts, timeout=_SEARCH_TIMEOUT, config=config)
    if data is None:
        return raw or "[ERROR] web_search: no parseable result from engine"
    if data.get("error"):
        return f"[web_search FAILED] provider={data.get('provider', provider)}: {data['error']}"
    hits = data.get("hits", [])
    if not hits:
        return f"[web_search] provider={data.get('provider', provider)} — no results for {query!r}"
    lines = [f"[web_search] {data.get('count', len(hits))} results for {query!r}:"]
    for i, h in enumerate(hits, 1):
        lines.append(f"{i}. {h.get('title', '')}\n   {h.get('url', '')}")
        snippet = h.get("snippet", "")
        if snippet:
            lines.append(f"   {snippet}")
    return "\n".join(lines)


OPEN_WEB_TOOLS = [web_search, web_fetch]
