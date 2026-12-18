"""Immutable HTTP exchange evidence with verbatim quote verification.

Every captured request/response is written once under
``evidence/exchanges/<id>.json`` with canonical SHA-256 digests. Findings link
to exchange IDs through ``findings/evidence-links.json``; verification checks
that every cited exchange still validates and that supplied quotes appear
verbatim in the captured request or response.
"""

from __future__ import annotations

import hashlib
import json
import re
import time
import uuid
from pathlib import Path
from typing import Any

from langchain_core.tools import tool

from decepticon_core.utils.engagement_workspace import current_run_workspace

_SAFE_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$")
_MAX_BODY_CHARS = 512 * 1024
_MAX_HEADER_CHARS = 64 * 1024


def _json(data: Any) -> str:
    return json.dumps(data, indent=2, default=str, ensure_ascii=False)


def _workspace() -> Path:
    return current_run_workspace()


def _exchange_dir() -> Path:
    return _workspace() / "evidence" / "exchanges"


def _links_path() -> Path:
    return _workspace() / "findings" / "evidence-links.json"


def _safe_id(value: str, label: str, *, allow_empty: bool = False) -> str:
    value = value.strip()
    if not value and allow_empty:
        return ""
    if not _SAFE_ID.match(value):
        raise ValueError(f"{label} must be a canonical identifier")
    return value


def _headers(raw: str) -> dict[str, str]:
    if not raw.strip():
        return {}
    parsed = json.loads(raw)
    if not isinstance(parsed, dict):
        raise ValueError("headers JSON must be an object")
    headers: dict[str, str] = {}
    for key, value in parsed.items():
        name = str(key).strip()
        text = str(value).strip()
        if not name or len(name) > 256 or len(text) > _MAX_HEADER_CHARS:
            raise ValueError("invalid header name or value")
        headers[name] = text
    return headers


def _bounded_body(value: str, label: str) -> str:
    if len(value) > _MAX_BODY_CHARS:
        raise ValueError(f"{label} exceeds {_MAX_BODY_CHARS} characters")
    return value


def _header_text(value: Any) -> str:
    if not isinstance(value, dict):
        return ""
    return "\n".join(f"{key}: {val}" for key, val in sorted(value.items()))


def _digest(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _request_text(record: dict[str, Any]) -> str:
    return (
        f"{record['method']} {record['url']}\n"
        f"{_header_text(record.get('request_headers'))}\n\n"
        f"{record.get('request_body', '')}"
    )


def _response_text(record: dict[str, Any]) -> str:
    return (
        f"HTTP {record.get('response_status', 0)}\n"
        f"{_header_text(record.get('response_headers'))}\n\n"
        f"{record.get('response_body', '')}"
    )


def _validate_record(expected_id: str, record: Any) -> dict[str, Any]:
    if not isinstance(record, dict):
        raise ValueError("exchange record must be an object")
    if record.get("id") != expected_id:
        raise ValueError(f"exchange {expected_id} has a mismatched identity")
    for key in ("method", "url"):
        if not isinstance(record.get(key), str) or not record[key]:
            raise ValueError(f"exchange {expected_id} is missing {key}")
    if record.get("request_sha256") != _digest(_request_text(record)):
        raise ValueError(f"exchange {expected_id} request digest does not match")
    if record.get("response_sha256") != _digest(_response_text(record)):
        raise ValueError(f"exchange {expected_id} response digest does not match")
    return record


def _record_path(exchange_id: str) -> Path:
    return _exchange_dir() / f"{_safe_id(exchange_id, 'exchange_id')}.json"


def _load_record(exchange_id: str) -> dict[str, Any]:
    path = _record_path(exchange_id)
    if not path.is_file() or path.is_symlink():
        raise ValueError(f"exchange not found: {exchange_id}")
    try:
        record = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"exchange {exchange_id} is unreadable: {exc}") from exc
    return _validate_record(exchange_id, record)


def _write_json_atomic(path: Path, value: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.{uuid.uuid4().hex}.tmp")
    tmp.write_text(json.dumps(value, indent=2, sort_keys=True, default=str), encoding="utf-8")
    tmp.replace(path)


def _load_links() -> dict[str, Any]:
    path = _links_path()
    if not path.exists():
        return {"findings": {}}
    try:
        loaded = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"evidence links are unreadable: {exc}") from exc
    if not isinstance(loaded, dict) or not isinstance(loaded.get("findings", {}), dict):
        raise ValueError("evidence links are malformed")
    loaded.setdefault("findings", {})
    return loaded


def _attach(finding_id: str, exchange_ids: list[str], role: str, supports: str) -> dict[str, Any]:
    finding_id = _safe_id(finding_id, "finding_id")
    if not exchange_ids:
        raise ValueError("exchange_ids is required")
    cleaned = list(dict.fromkeys(_safe_id(item, "exchange_id") for item in exchange_ids))
    for exchange_id in cleaned:
        _load_record(exchange_id)
    links = _load_links()
    link = links["findings"].setdefault(
        finding_id, {"finding_id": finding_id, "exchange_ids": [], "attachments": []}
    )
    existing = list(link.get("exchange_ids", []))
    for exchange_id in cleaned:
        if exchange_id not in existing:
            existing.append(exchange_id)
    link["exchange_ids"] = existing
    link["attachments"].append(
        {
            "exchange_ids": cleaned,
            "role": role.strip() or "proof",
            "supports": supports.strip(),
            "attached_at": time.time(),
        }
    )
    _write_json_atomic(_links_path(), links)
    return {"attached": True, "finding_id": finding_id, "link": link}


@tool
def capture_http_exchange(
    url: str,
    method: str = "GET",
    request_headers_json: str = "{}",
    request_body: str = "",
    response_status: int = 0,
    response_headers_json: str = "{}",
    response_body: str = "",
    agent: str = "",
    objective_id: str = "",
    finding_id: str = "",
    tags: str = "",
    exchange_id: str = "",
) -> str:
    """Capture one HTTP request/response as immutable, digest-verified evidence.

    WHEN TO USE: Record the exact request and response that supports a finding
    or proves a negative result. Optional finding_id links the exchange
    immediately.
    """
    try:
        url = url.strip()
        if not url or len(url) > 8000:
            raise ValueError("url is required and must be at most 8000 characters")
        method = method.strip().upper()
        if not method or len(method) > 16 or not re.fullmatch(r"[A-Z0-9-]+", method):
            raise ValueError("method must be a short HTTP token")
        if response_status < 0 or response_status > 999:
            raise ValueError("response_status must be between 0 and 999")
        request_headers = _headers(request_headers_json)
        response_headers = _headers(response_headers_json)
        request_body = _bounded_body(request_body, "request_body")
        response_body = _bounded_body(response_body, "response_body")
        finding_id = _safe_id(finding_id, "finding_id", allow_empty=True)
        exchange_id = _safe_id(exchange_id, "exchange_id", allow_empty=True)
        if not exchange_id:
            exchange_id = f"x-{int(time.time())}-{uuid.uuid4().hex[:6]}"
        path = _record_path(exchange_id)
        if path.exists():
            raise ValueError(f"exchange already exists: {exchange_id}")
        host = url.split("://", 1)[-1].split("/", 1)[0].lower()
        record: dict[str, Any] = {
            "id": exchange_id,
            "method": method,
            "url": url,
            "host": host,
            "request_headers": request_headers,
            "request_body": request_body,
            "response_status": response_status,
            "response_headers": response_headers,
            "response_body": response_body,
            "agent": agent.strip()[:120],
            "objective_id": objective_id.strip()[:120],
            "finding_id": finding_id,
            "tags": [tag.strip() for tag in tags.split(",") if tag.strip()][:32],
            "captured_at": time.time(),
        }
        record["request_sha256"] = _digest(_request_text(record))
        record["response_sha256"] = _digest(_response_text(record))
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("x", encoding="utf-8") as fh:
            fh.write(json.dumps(record, indent=2, sort_keys=True, default=str))
        result: dict[str, Any] = {"captured": True, "exchange": record}
        if finding_id:
            result["finding"] = _attach(finding_id, [exchange_id], "proof", "")
        return _json(result)
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        return _json({"error": str(exc)})


@tool
def list_http_exchanges(
    host: str = "", url_contains: str = "", agent: str = "", limit: int = 100
) -> str:
    """List captured HTTP exchanges newest first (bodies omitted)."""
    directory = _exchange_dir()
    if not directory.is_dir():
        return _json({"total": 0, "exchanges": []})
    records: list[dict[str, Any]] = []
    invalid: list[str] = []
    for path in sorted(directory.glob("*.json")):
        if path.is_symlink() or not path.is_file():
            continue
        exchange_id = path.stem
        if not _SAFE_ID.match(exchange_id):
            continue
        try:
            record = _load_record(exchange_id)
        except ValueError:
            invalid.append(exchange_id)
            continue
        if host and record.get("host") != host.lower():
            continue
        if url_contains and url_contains not in record.get("url", ""):
            continue
        if agent and record.get("agent") != agent:
            continue
        records.append(record)
    records.sort(key=lambda item: item.get("captured_at", 0), reverse=True)
    records = records[: max(1, min(limit, 500))]
    return _json(
        {
            "total": len(records),
            "invalid": invalid,
            "exchanges": [
                {
                    key: record.get(key)
                    for key in (
                        "id",
                        "method",
                        "url",
                        "host",
                        "response_status",
                        "agent",
                        "finding_id",
                        "tags",
                        "captured_at",
                        "request_sha256",
                        "response_sha256",
                    )
                }
                for record in records
            ],
        }
    )


@tool
def get_http_exchange(exchange_id: str) -> str:
    """Read one captured HTTP exchange by id."""
    try:
        return _json({"exchange": _load_record(exchange_id)})
    except ValueError as exc:
        return _json({"error": str(exc)})


@tool
def attach_finding_evidence(
    finding_id: str, exchange_ids: str, role: str = "proof", supports: str = ""
) -> str:
    """Attach captured exchange IDs to a finding with role and supported claim."""
    try:
        ids = [item.strip() for item in exchange_ids.split(",") if item.strip()]
        return _json(_attach(finding_id, ids, role, supports))
    except ValueError as exc:
        return _json({"error": str(exc)})


@tool
def verify_finding_evidence(finding_id: str, exchange_ids: str = "", quotes: str = "") -> str:
    """Verify evidence IDs and that quotes appear verbatim in captured traffic.

    Fails closed on missing or tampered exchange records, or any quote that
    does not appear exactly in the captured request or response body.
    """
    try:
        finding_id = _safe_id(finding_id, "finding_id")
        requested = [item.strip() for item in exchange_ids.split(",") if item.strip()]
        if not requested:
            requested = list(_load_links()["findings"].get(finding_id, {}).get("exchange_ids", []))
        requested = list(dict.fromkeys(requested))
        quote_list = [item for item in quotes.split("\n") if item.strip()]
        missing_exchanges: list[str] = []
        tampered_exchanges: list[str] = []
        corpus: list[str] = []
        for exchange_id in requested:
            try:
                record = _load_record(exchange_id)
            except ValueError:
                if _record_path(exchange_id).exists():
                    tampered_exchanges.append(exchange_id)
                else:
                    missing_exchanges.append(exchange_id)
                continue
            corpus.extend(
                [
                    record.get("request_body", ""),
                    record.get("response_body", ""),
                    _request_text(record),
                    _response_text(record),
                ]
            )
        missing_quotes = [
            quote for quote in quote_list if not any(quote in text for text in corpus)
        ]
        verified = bool(requested and quote_list) and not (
            missing_exchanges or tampered_exchanges or missing_quotes
        )
        return _json(
            {
                "verified": verified,
                "finding_id": finding_id,
                "exchange_ids": requested,
                "checked_exchanges": len(requested)
                - len(missing_exchanges)
                - len(tampered_exchanges),
                "missing_exchanges": missing_exchanges,
                "tampered_exchanges": tampered_exchanges,
                "quotes_checked": len(quote_list),
                "missing_quotes": missing_quotes,
            }
        )
    except (OSError, ValueError) as exc:
        return _json({"error": str(exc)})
