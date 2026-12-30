"""HITLApprovalMiddleware — human-in-the-loop checkpoint approval for high-impact tool calls.

Autonomous execution on real client infrastructure cannot be all-or-nothing.
Some actions need a human stop-the-line gate:

- Deploying a C2 implant on production.
- Dumping credentials from a domain controller.
- Lateral move into PCI / HIPAA scope.
- Pushing a SIEM detection rule that could mute real alerts.
- Any action whose blast radius exceeds the operator's stated risk tolerance.

This middleware intercepts tool calls whose names or arguments match a
configurable policy and pauses the run until the operator approves,
denies, or redirects the action via a pluggable transport.

Transport abstraction
---------------------
The middleware does NOT hardcode any specific event-log format. PR #303
(events.jsonl) and any future operator-UI bridge plug in via the
:class:`ApprovalTransport` protocol: the middleware emits an
:class:`ApprovalRequest`, awaits a :class:`ApprovalDecision`, and applies
it. The default :class:`InProcessApprovalTransport` is useful for unit
tests; the file-backed :class:`FileBackedApprovalTransport` reads/writes
a JSONL queue compatible with the eventual #303 wire format.

Policy
------
Approval policy is declarative and OPPLAN-matrix-aware: each entry maps
an ATT&CK technique tag (T1003, T1059, etc.) to a required approval
action. Tool-name patterns are a secondary lever for tools that don't
carry technique tags.

Resolution
----------
On a matching tool call, the middleware:
1. Builds an :class:`ApprovalRequest` describing the tool, args (with
   secret-redaction), engagement scope, and matched policy.
2. Calls ``transport.submit(request)`` to publish it to the operator UI.
   An ``audit_only`` rule stops here and runs the tool without waiting.
3. Polls ``transport.wait_for_decision(request.id, timeout)`` up to the
   policy-configured timeout.
4. Applies the decision:
   - ``allow``: pass through to the inner handler.
   - ``deny``: return a structured ToolMessage explaining the denial.
   - ``redirect``: pass through the operator-supplied replacement args.
   - ``timeout`` (no response): default to ``deny`` for safety.

Stack ordering
--------------
Place above SafeCommand so RoE refusals still fire after operator
approval (operator approval cannot override RoE — defense in depth)::

    HITLApproval -> SafeCommand -> PromptInjectionShield -> <skill layer>

The TODO note marks where the Skillogy / OPPLAN-matrix landings will
shift the policy resolution: technique-tagged objectives will be the
primary policy key once the matrix lands; tool-name patterns become a
fallback.
"""

from __future__ import annotations

import json
import logging
import os
import re
import time
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Protocol, runtime_checkable

from langchain.agents.middleware import AgentMiddleware
from langchain_core.messages import ToolMessage
from langgraph.types import Command
from typing_extensions import override

from decepticon.middleware._tool_request import (
    override_tool_args,
)
from decepticon.middleware._tool_request import (
    tool_args as _request_tool_args,
)
from decepticon.middleware._tool_request import (
    tool_call_id as _request_tool_call_id,
)
from decepticon.middleware._tool_request import (
    tool_name as _request_tool_name,
)

log = logging.getLogger(__name__)


@dataclass
class ApprovalPolicyRule:
    """Single approval rule. Either ``technique_tag`` or ``tool_pattern`` MUST be set."""

    technique_tag: str | None = None
    tool_pattern: str | None = None
    timeout_seconds: float = 300.0
    default_on_timeout: str = "deny"
    reason: str = ""
    # Record the call and run it at once; no operator decision is awaited.
    audit_only: bool = False


@dataclass
class ApprovalRequest:
    """A pending approval emitted to the operator UI."""

    request_id: str
    engagement_name: str
    agent_name: str
    tool_name: str
    tool_args_redacted: dict[str, Any]
    matched_rule: ApprovalPolicyRule
    reason: str
    created_at: float
    metadata: dict[str, Any] = field(default_factory=dict)

    def to_jsonl(self) -> str:
        return json.dumps(
            {
                # A distinct kind, so operator UIs do not show it as pending.
                "kind": "approval_audit" if self.matched_rule.audit_only else "approval_request",
                "request_id": self.request_id,
                "engagement_name": self.engagement_name,
                "agent_name": self.agent_name,
                "tool_name": self.tool_name,
                "tool_args_redacted": self.tool_args_redacted,
                "matched_rule": {
                    "technique_tag": self.matched_rule.technique_tag,
                    "tool_pattern": self.matched_rule.tool_pattern,
                    "timeout_seconds": self.matched_rule.timeout_seconds,
                    "default_on_timeout": self.matched_rule.default_on_timeout,
                    "audit_only": self.matched_rule.audit_only,
                },
                "reason": self.reason,
                "created_at": self.created_at,
                "metadata": self.metadata,
            },
            default=str,
        )


@dataclass
class ApprovalDecision:
    """Operator response: allow / deny / redirect."""

    request_id: str
    action: str
    operator_note: str = ""
    redirect_args: dict[str, Any] | None = None
    decided_at: float = 0.0


@runtime_checkable
class ApprovalTransport(Protocol):
    """Transport contract for shuttling approvals between agent runtime and operator UI.

    PR #303 events.jsonl + future WebSocket bridge implement this protocol.
    """

    def submit(self, request: ApprovalRequest) -> None: ...

    def wait_for_decision(self, request_id: str, timeout: float) -> ApprovalDecision | None: ...


class InProcessApprovalTransport:
    """In-memory transport for tests and single-process operator UIs.

    Operator code calls :meth:`provide_decision` to unblock a pending request.
    """

    def __init__(self) -> None:
        self._pending: dict[str, ApprovalRequest] = {}
        self._decisions: dict[str, ApprovalDecision] = {}

    def submit(self, request: ApprovalRequest) -> None:
        self._pending[request.request_id] = request

    def provide_decision(self, decision: ApprovalDecision) -> None:
        self._decisions[decision.request_id] = decision

    def wait_for_decision(self, request_id: str, timeout: float) -> ApprovalDecision | None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if request_id in self._decisions:
                return self._decisions.pop(request_id)
            time.sleep(0.05)
        return None

    def pending(self) -> list[ApprovalRequest]:
        return [r for r in self._pending.values() if not r.matched_rule.audit_only]


class FileBackedApprovalTransport:
    """JSONL-backed transport compatible with the planned events.jsonl wire format.

    Writes ``approval_request`` records to ``requests_path`` and polls
    ``decisions_path`` for matching ``approval_decision`` records. Both
    files are append-only; consumers (operator UI, web dashboard) tail
    ``requests_path`` and append to ``decisions_path``.

    Decisions are matched by ``request_id`` so multiple approvals can be
    in flight concurrently without ordering coupling. Once a decision is
    consumed the transport records the byte offset so a subsequent call
    starts reading from the next line.
    """

    def __init__(
        self,
        requests_path: str | Path,
        decisions_path: str | Path,
        *,
        poll_interval: float = 0.25,
    ) -> None:
        self._requests_path = Path(requests_path)
        self._decisions_path = Path(decisions_path)
        self._requests_path.parent.mkdir(parents=True, exist_ok=True)
        self._decisions_path.parent.mkdir(parents=True, exist_ok=True)
        self._poll_interval = poll_interval
        self._decisions_offset = 0
        self._consumed_ids: set[str] = set()
        self._pending_decisions: dict[str, ApprovalDecision] = {}

    def submit(self, request: ApprovalRequest) -> None:
        with self._requests_path.open("a", encoding="utf-8") as fh:
            fh.write(request.to_jsonl() + "\n")

    def _scan_decisions(self) -> list[ApprovalDecision]:
        if not self._decisions_path.exists():
            return []
        out: list[ApprovalDecision] = []
        with self._decisions_path.open("r", encoding="utf-8") as fh:
            fh.seek(self._decisions_offset)
            while True:
                line = fh.readline()
                if not line:
                    break
                self._decisions_offset = fh.tell()
                line = line.strip()
                if not line:
                    continue
                try:
                    obj = json.loads(line)
                except json.JSONDecodeError:
                    log.warning("malformed decision line skipped")
                    continue
                if obj.get("kind") != "approval_decision":
                    continue
                rid = obj.get("request_id")
                if not rid or rid in self._consumed_ids:
                    continue
                out.append(
                    ApprovalDecision(
                        request_id=rid,
                        action=str(obj.get("action") or "deny"),
                        operator_note=str(obj.get("operator_note") or ""),
                        redirect_args=obj.get("redirect_args"),
                        decided_at=float(obj.get("decided_at") or time.time()),
                    )
                )
        return out

    def wait_for_decision(self, request_id: str, timeout: float) -> ApprovalDecision | None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            for decision in self._scan_decisions():
                self._pending_decisions.setdefault(decision.request_id, decision)
            decision = self._pending_decisions.pop(request_id, None)
            if decision is not None:
                self._consumed_ids.add(request_id)
                return decision
            time.sleep(self._poll_interval)
        return None


_REDACTED = "***REDACTED***"

_DEFAULT_SECRET_KEYS = frozenset({"auth", "authorization", "cookies", "session"})
_SECRET_KEY_PARTS = (
    "password",
    "passwd",
    "passphrase",
    "secret",
    "api_key",
    "apikey",
    "access_key",
    "accesskey",
    "private_key",
    "privatekey",
    "credential",
)
# Suffixes, not substrings: ``max_tokens`` and ``author`` are not secrets.
_SECRET_KEY_SUFFIXES = ("token", "pass", "pwd", "cookie", "_auth")

# A shell or JSON value: quoted (optionally with escaped quotes) or a bare word.
_VALUE = (
    r"""(?:\\"[^"\r\n]*"|"(?:[^"\\]|\\.)*"|'[^'\r\n]*'"""
    r"""|["']?[^\s"';|&]+)"""
)
# Best-effort masking of credentials written inside free text such as a shell
# command. Hosts, ports and paths stay visible because the operator needs them
# to judge the call. Keep in step with ``runtime/quantum-agent/src/hitl.rs``;
# both run ``runtime/quantum-agent/fixtures/hitl_redaction_cases.json``.
_SECRET_TEXT_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = tuple(
    (re.compile(pattern), replacement.replace("@@", _REDACTED))
    for pattern, replacement in (
        (r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\Z)", "@@"),
        # Authorization / Cookie headers, up to the closing quote or line end.
        (
            r"""(?i)(\b(?:authorization|cookie)\\?["']?\s*[:=]\s*\\?["']?)[^"'\\\r\n]+""",
            r"\g<1>@@",
        ),
        (r"""(?i)(\bbearer\s+)[^\s"'\\]+""", r"\g<1>@@"),
        # user:password@host, with or without a URL scheme.
        (r"""(\w:)[^\s/"']{1,256}@""", r"\g<1>@@@"),
        # password=..., "api_key": "...", PGPASSWORD=..., --token=...
        (
            r"""(?i)((?:pass(?:word|wd|phrase|code)?s?(?:[_-][\w-]{0,32})?|pwd|sess(?:ion)?[_-]?id"""
            r"""|(?:secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential)[\w-]{0,32})"""
            r"""\\?["']?\s*[:=]\s*)""" + _VALUE,
            r"\g<1>@@",
        ),
        # --password VALUE
        (
            r"""(?i)(\s--?(?:[\w-]{0,32}[_-])?(?:password|passwd|passphrase|pass|pw|secret|token"""
            r"""|api[_-]?key)\s+)""" + _VALUE,
            r"\g<1>@@",
        ),
        # curl -u user:password, smbclient -U user%password
        (
            r"""((?:\bcurl\b[^|;\r\n]{0,512}?\s-u|\s(?:-U|--user|--proxy-user))[\s=]*["']?[^\s:%"']{1,64}[:%])[^\s"']+""",
            r"\g<1>@@",
        ),
        # ``-p`` is a port or a path for most tools, so only for password clients.
        (
            r"""(\b(?:sshpass|mysql\w*|mariadb[\w-]*|mongo\w*|nxc|netexec|crackmapexec|cme"""
            r"""|evil-winrm|hydra|medusa)\b[^|;&\r\n]{0,512}?\s-p\s*)""" + _VALUE,
            r"\g<1>@@",
        ),
        # Pass-the-hash arguments.
        (r"""(\s(?:-H|--?hashes|--hash)[\s=]+["']?)[0-9a-fA-F:]{32,65}""", r"\g<1>@@"),
        # Self-identifying tokens: JWT, AWS key id, sk- keys, GitHub tokens.
        (
            r"\b(?:eyJ[\w-]{6,}\.[\w-]{6,}\.[\w-]{6,}|(?:AKIA|ASIA)[0-9A-Z]{16}"
            r"|sk-[\w-]{16,}|gh[pousr]_\w{20,})",
            "@@",
        ),
    )
)


def _is_secret_key(key: Any) -> bool:
    name = str(key).lower().replace("-", "_")
    return (
        name in _DEFAULT_SECRET_KEYS
        or name.endswith(_SECRET_KEY_SUFFIXES)
        or any(part in name for part in _SECRET_KEY_PARTS)
    )


def _redact(args: Any) -> Any:
    if isinstance(args, dict):
        return {k: (_REDACTED if _is_secret_key(k) else _redact(v)) for k, v in args.items()}
    if isinstance(args, (list, tuple)):
        return [_redact(v) for v in args]
    if isinstance(args, str):
        for pattern, replacement in _SECRET_TEXT_PATTERNS:
            args = pattern.sub(replacement, args)
    return args


class HITLApprovalMiddleware(AgentMiddleware):
    """Pause tool execution and request operator approval for high-impact actions.

    See module docstring for stack ordering and policy semantics.

    TODO(OPPLAN matrix migration): once the OPPLAN -> ATT&CK matrix
    redesign lands, policy resolution should prefer technique-tag
    matching from the active objective; tool-name patterns remain as a
    fallback for unmapped tools. The data shape here already supports
    technique-tag rules — only the resolution order needs to flip.

    TODO(events.jsonl wiring): PR #303 lands a unified events.jsonl
    event log. When it merges, replace the FileBackedApprovalTransport's
    bespoke files with the unified log: ``approval_request`` and
    ``approval_decision`` records share the same file, matched by
    ``kind`` and ``request_id``. The transport contract here does not
    change; only its implementation does.
    """

    def __init__(
        self,
        policy: list[ApprovalPolicyRule],
        transport: ApprovalTransport | None = None,
        *,
        engagement_name: str = "",
        agent_name: str = "",
    ) -> None:
        super().__init__()
        self._policy = policy
        # Static transport (tests / single-process UIs). When None, the
        # transport is resolved per request from the request's workspace
        # so a long-lived server serving many engagements writes
        # approvals to the correct workspace (see _resolve_transport).
        self._transport = transport
        self._transport_cache: dict[tuple[str, str], ApprovalTransport] = {}
        self._engagement_name = engagement_name
        self._agent_name = agent_name

    def _resolve_transport(self, request: Any) -> ApprovalTransport:
        if self._transport is not None:
            return self._transport
        from decepticon_core.utils.trusted_state import trusted_approvals_dir

        state = getattr(request, "state", None) or {}
        get = state.get if hasattr(state, "get") else (lambda _k, _d=None: None)
        workspace = get("workspace_path") or os.environ.get(
            "DECEPTICON_WORKSPACE_PATH", "/workspace"
        )
        workspace = str(workspace)
        trusted = trusted_approvals_dir(workspace)
        if trusted is not None:
            approvals = trusted
            approvals.mkdir(parents=True, exist_ok=True, mode=0o700)
        else:
            approvals = Path(workspace) / "approvals"
        cache_key = (workspace, str(approvals))
        cached = self._transport_cache.get(cache_key)
        if cached is not None:
            return cached
        transport = FileBackedApprovalTransport(
            approvals / "requests.jsonl",
            approvals / "decisions.jsonl",
        )
        self._transport_cache[cache_key] = transport
        return transport

    def _match_rule(self, tool_name: str, technique_tag: str | None) -> ApprovalPolicyRule | None:
        for rule in self._policy:
            if rule.technique_tag and technique_tag and rule.technique_tag == technique_tag:
                return rule
            if rule.tool_pattern and re.search(rule.tool_pattern, tool_name):
                return rule
        return None

    def _engagement(self, request: Any) -> str:
        state = getattr(request, "state", None) or {}
        get = state.get if hasattr(state, "get") else (lambda _k, _d=None: None)
        return (
            get("engagement_name", "")
            or self._engagement_name
            or os.environ.get("DECEPTICON_ENGAGEMENT_ID", "")
        )

    def _technique_tag(self, request: Any) -> str | None:
        state = getattr(request, "state", None) or {}
        get = state.get if hasattr(state, "get") else (lambda _k, _d=None: None)
        objective = get("current_objective") if get else None
        if isinstance(objective, dict):
            tag = objective.get("technique_id") or objective.get("mitre")
            if isinstance(tag, str):
                return tag
            if isinstance(tag, list) and tag:
                return str(tag[0])
        return None

    def _build_request(
        self,
        tool_name: str,
        tool_args: Any,
        rule: ApprovalPolicyRule,
        request: Any,
    ) -> ApprovalRequest:
        return ApprovalRequest(
            request_id=str(uuid.uuid4()),
            engagement_name=self._engagement(request),
            agent_name=self._agent_name,
            tool_name=tool_name,
            tool_args_redacted=_redact(tool_args or {}),
            matched_rule=rule,
            reason=rule.reason or "policy match",
            created_at=time.time(),
        )

    def _decision_to_response(
        self,
        decision: ApprovalDecision | None,
        rule: ApprovalPolicyRule,
        request: Any,
        handler,
    ):
        if decision is None:
            action = rule.default_on_timeout
            note = (
                f"no operator response within {rule.timeout_seconds:.0f}s; "
                f"defaulting to ``{action}``"
            )
        else:
            action = decision.action
            note = decision.operator_note

        tool_call_id = _request_tool_call_id(request) if request else ""
        tool_name = _request_tool_name(request) if request else ""
        if action == "allow":
            return handler(request)
        if action == "redirect" and decision and decision.redirect_args is not None:
            return handler(override_tool_args(request, decision.redirect_args))
        denial_text = f"HITL gate denied tool call ``{tool_name}``" + (f": {note}" if note else "")
        return ToolMessage(
            content=denial_text,
            tool_call_id=tool_call_id,
            name=tool_name,
            status="error",
        )

    async def _adecision_to_response(
        self,
        decision: ApprovalDecision | None,
        rule: ApprovalPolicyRule,
        request: Any,
        handler,
    ):
        if decision is None:
            action = rule.default_on_timeout
            note = (
                f"no operator response within {rule.timeout_seconds:.0f}s; "
                f"defaulting to ``{action}``"
            )
        else:
            action = decision.action
            note = decision.operator_note

        tool_call_id = _request_tool_call_id(request) if request else ""
        tool_name = _request_tool_name(request) if request else ""
        if action == "allow":
            return await handler(request)
        if action == "redirect" and decision and decision.redirect_args is not None:
            return await handler(override_tool_args(request, decision.redirect_args))
        denial_text = f"HITL gate denied tool call ``{tool_name}``" + (f": {note}" if note else "")
        return ToolMessage(
            content=denial_text,
            tool_call_id=tool_call_id,
            name=tool_name,
            status="error",
        )

    @override
    def wrap_tool_call(self, request, handler) -> ToolMessage | Command:
        tool_name = _request_tool_name(request)
        tool_args = _request_tool_args(request)
        rule = self._match_rule(tool_name, self._technique_tag(request))
        if rule is None:
            return handler(request)
        transport = self._resolve_transport(request)
        appr = self._build_request(tool_name, tool_args, rule, request)
        transport.submit(appr)
        if rule.audit_only:
            return handler(request)
        decision = transport.wait_for_decision(appr.request_id, rule.timeout_seconds)
        return self._decision_to_response(decision, rule, request, handler)

    @override
    async def awrap_tool_call(self, request, handler) -> ToolMessage | Command:
        tool_name = _request_tool_name(request)
        tool_args = _request_tool_args(request)
        rule = self._match_rule(tool_name, self._technique_tag(request))
        if rule is None:
            return await handler(request)
        import asyncio

        transport = self._resolve_transport(request)
        appr = self._build_request(tool_name, tool_args, rule, request)
        transport.submit(appr)
        if rule.audit_only:
            return await handler(request)
        # FileBackedApprovalTransport.wait_for_decision blocks on time.sleep;
        # offload to a worker thread so the LangGraph event loop stays live.
        decision = await asyncio.to_thread(
            transport.wait_for_decision, appr.request_id, rule.timeout_seconds
        )
        return await self._adecision_to_response(decision, rule, request, handler)


DEFAULT_HIGH_IMPACT_POLICY: list[ApprovalPolicyRule] = [
    ApprovalPolicyRule(
        technique_tag="T1003",
        timeout_seconds=300,
        default_on_timeout="deny",
        reason="OS Credential Dumping (T1003) requires operator approval.",
    ),
    ApprovalPolicyRule(
        technique_tag="T1486",
        timeout_seconds=600,
        default_on_timeout="deny",
        reason="Data Encrypted for Impact (T1486) — destructive operation.",
    ),
    ApprovalPolicyRule(
        technique_tag="T1485",
        timeout_seconds=600,
        default_on_timeout="deny",
        reason="Data Destruction (T1485) — destructive operation.",
    ),
    ApprovalPolicyRule(
        tool_pattern=r"^(sliver_implant|sliver_generate|c2_deploy)",
        timeout_seconds=300,
        default_on_timeout="deny",
        reason="C2 implant deployment requires explicit operator approval.",
    ),
    ApprovalPolicyRule(
        tool_pattern=r"^(sigma_to|yara_to)_",
        timeout_seconds=180,
        default_on_timeout="deny",
        reason="Pushing detection rules to production SIEM/EDR requires approval.",
    ),
    ApprovalPolicyRule(
        tool_pattern=r"^bash$",
        timeout_seconds=0,
        default_on_timeout="allow",
        audit_only=True,
        reason="(informational) bash invocation logged for audit only.",
    ),
]
