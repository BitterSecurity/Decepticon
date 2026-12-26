"""Machine-readable RoE rules and target/command/time-window evaluators.

Operator/client creation supplies the machine scope in plan/roe.json.
The runtime guardrail refuses gated tools when configuration is missing.
Legacy mode keys are ignored: audit/warn/enforce are not runtime switches.

Explicit denials precede a nonempty allowlist. Rules support host/IP/CIDR,
single-label domain globs, forbidden-command regexes and testing windows.
Concurrency and cadence are consumed by the middleware, not this evaluator.

Fail-closed invariant: absent state is never read as configured state.
``MachineEnforcement()`` and ``MachineEnforcement.from_dict(None/{})`` are
unconfigured, and every evaluator refuses an unconfigured ruleset.
``evaluate_target`` additionally requires a nonempty ``in_scope`` allowlist:
an empty allowlist is a missing authorization, never an allow-all default
(the OpenShell policy compiler and engagement provisioning already require
scope entries, so no stock flow produces a legitimate empty allowlist).
"""

from __future__ import annotations

import ipaddress
import logging
import re
from dataclasses import dataclass, field
from datetime import datetime, timezone
from typing import Any, Iterable
from urllib.parse import urlsplit

log = logging.getLogger(__name__)


_DEFAULT_FORBIDDEN_DESTS: tuple[str, ...] = (
    "169.254.169.254",
    "fd00:ec2::254",
    "metadata.google.internal",
    "metadata.azure.com",
    "100.100.100.200",
)

# Categorical high-collateral TLDs. A typo or an over-broad subdomain glob
# that wanders onto a government, military, education, or international-org
# host is the kind of mistake that turns an authorized engagement into a CFAA
# / law-enforcement incident, so they are denied by default and the operator
# must consciously opt in (``allow_sensitive_tlds: true``) to scope one — the
# same default-deny posture as the cloud-metadata endpoints above.
_DEFAULT_SENSITIVE_TLDS: tuple[str, ...] = (".gov", ".mil", ".edu", ".int")


@dataclass(frozen=True, slots=True)
class ScopeRule:
    """One in-scope or out-of-scope entry."""

    pattern: str
    kind: str = "auto"

    def resolved_kind(self) -> str:
        if self.kind != "auto":
            return self.kind
        try:
            ipaddress.ip_network(self.pattern, strict=False)
            return "cidr"
        except ValueError:
            pass
        if "*" in self.pattern or "?" in self.pattern:
            return "domain-glob"
        if any(ch.isdigit() and not ch.isalpha() for ch in self.pattern[:1]):
            try:
                ipaddress.ip_address(self.pattern)
                return "ip"
            except ValueError:
                pass
        return "host"


@dataclass(frozen=True, slots=True)
class MachineEnforcement:
    """Runtime-enforceable RoE rules."""

    # True only when a valid machine RoE block (or explicit rules) was
    # supplied. ``None`` (the default) derives it from whether any
    # enforcement field is present, so the zero value
    # ``MachineEnforcement()`` is unconfigured — missing/malformed RoE is
    # fail-closed for gated tools, never an implicit allow-all.
    configured: bool | None = None
    in_scope: tuple[ScopeRule, ...] = field(default_factory=tuple)
    out_of_scope: tuple[ScopeRule, ...] = field(default_factory=tuple)
    forbidden_destinations: tuple[str, ...] = field(default_factory=tuple)
    forbidden_command_patterns: tuple[str, ...] = field(default_factory=tuple)
    allow_cloud_metadata: bool = False
    allow_sensitive_tlds: bool = False
    max_concurrent_connections: int | None = None
    min_inter_request_delay_ms: int = 0
    authorized_windows: tuple[tuple[datetime, datetime], ...] = field(default_factory=tuple)
    blackout_windows: tuple[tuple[datetime, datetime], ...] = field(default_factory=tuple)

    def __post_init__(self) -> None:
        for name in ("authorized_windows", "blackout_windows"):
            windows = getattr(self, name)
            if windows:
                object.__setattr__(
                    self,
                    name,
                    tuple(
                        _normalize_window(start, end, f"machine_enforcement.{name}[{index}]")
                        for index, (start, end) in enumerate(windows)
                    ),
                )
        if self.configured is None:
            object.__setattr__(
                self,
                "configured",
                bool(
                    self.in_scope
                    or self.out_of_scope
                    or self.forbidden_destinations
                    or self.forbidden_command_patterns
                    or self.authorized_windows
                    or self.blackout_windows
                ),
            )

    @classmethod
    def from_dict(cls, data: dict[str, Any] | None) -> MachineEnforcement:
        """Parse a ``machine_enforcement`` block; anything else is unconfigured.

        Malformed field types (a bare string where a list belongs, a
        non-numeric delay, ...) degrade to empty fields rather than raising
        or being iterated character by character. Permission flags and time
        windows are stricter: malformed supplied values raise rather than
        widening authorization through coercion or discarded restrictions.
        """
        if not isinstance(data, dict) or not data:
            return cls()
        for name in ("allow_cloud_metadata", "allow_sensitive_tlds"):
            if name in data and not isinstance(data[name], bool):
                raise ValueError(f"machine_enforcement.{name} must be a JSON boolean")
        return cls(
            in_scope=tuple(_parse_rules(data.get("in_scope"))),
            out_of_scope=tuple(_parse_rules(data.get("out_of_scope"))),
            forbidden_destinations=_parse_str_tuple(data.get("forbidden_destinations")),
            forbidden_command_patterns=_parse_str_tuple(data.get("forbidden_command_patterns")),
            allow_cloud_metadata=data.get("allow_cloud_metadata", False),
            allow_sensitive_tlds=data.get("allow_sensitive_tlds", False),
            max_concurrent_connections=_parse_optional_int(data.get("max_concurrent_connections")),
            min_inter_request_delay_ms=_parse_optional_int(data.get("min_inter_request_delay_ms"))
            or 0,
            authorized_windows=tuple(
                _parse_windows(data["authorized_windows"], "authorized_windows")
            )
            if "authorized_windows" in data
            else (),
            blackout_windows=tuple(_parse_windows(data["blackout_windows"], "blackout_windows"))
            if "blackout_windows" in data
            else (),
        )

    @classmethod
    def from_document(cls, data: Any) -> MachineEnforcement:
        """Parse a whole ``plan/roe.json`` document.

        A missing/non-object document or a missing/non-object
        ``machine_enforcement`` block is unconfigured.
        """
        block = data.get("machine_enforcement") if isinstance(data, dict) else None
        return cls.from_dict(block if isinstance(block, dict) else None)

    def effective_forbidden_destinations(self) -> tuple[str, ...]:
        if self.allow_cloud_metadata:
            return self.forbidden_destinations
        return self.forbidden_destinations + _DEFAULT_FORBIDDEN_DESTS


def _parse_str_tuple(items: Any) -> tuple[str, ...]:
    if not isinstance(items, (list, tuple)):
        return ()
    return tuple(item for item in items if isinstance(item, str) and item)


def _parse_optional_int(value: Any) -> int | None:
    if isinstance(value, bool) or value is None:
        return None
    try:
        return int(value)
    except (TypeError, ValueError):
        return None


def _parse_rules(items: Any) -> list[ScopeRule]:
    if not isinstance(items, (list, tuple)):
        return []
    rules: list[ScopeRule] = []
    for item in items:
        if isinstance(item, str) and not item.strip():
            continue
        if isinstance(item, str):
            rules.append(ScopeRule(pattern=item))
        elif isinstance(item, dict) and item.get("target"):
            rules.append(ScopeRule(pattern=str(item["target"]), kind=str(item.get("type", "auto"))))
    return rules


def split_scope_targets(targets: Iterable[str]) -> list[str]:
    """Split operator target entries that embed lists (``a, b`` / ``a b``).

    Orchestrators frequently pass several targets inside one string; a joined
    string would otherwise become a single scope rule no DNS name matches.
    """
    fragments: list[str] = []
    for raw in targets:
        fragments.extend(part for part in re.split(r"[,\s]+", raw or "") if part)
    return fragments


def _normalize_hostname(host: str) -> str:
    """Lowercase, strip the DNS trailing dot, and IDNA-encode non-ASCII.

    Parser matching is already case- and trailing-dot tolerant, but the egress
    DNS allowlist compares with ``fnmatchcase`` and CT logs / DNS spell names
    in lowercase punycode — the generated scope is normalized to that form.
    An IDNA failure keeps the lowercased raw value.
    """
    value = (host or "").strip().rstrip(".").lower()
    if not value:
        return ""
    try:
        value.encode("ascii")
    except UnicodeEncodeError:
        try:
            value = value.encode("idna").decode("ascii")
        except UnicodeError:
            return value
    return value


def normalize_scope_target(raw: str) -> str:
    """Reduce an engagement target to a scope-rule pattern.

    URLs (and scheme-relative ``//host`` forms) collapse to their hostname —
    the parser/egress match on host, not path. CIDRs normalize to the canonical
    network address (``10.0.0.5/24`` -> ``10.0.0.0/24``); only values carrying a
    ``/`` are treated as networks, so a bare IP/host is not silently rewritten
    to ``/32``. A ``host:port`` target authorizes the host on **all ports** —
    the RoE is host-scoped and ports are not part of the network enforcement.
    """
    value = (raw or "").strip()
    if not value:
        return ""
    if "://" in value or value.startswith("//"):
        host = urlsplit(value).hostname
        return _normalize_hostname(host or "")
    if "/" in value:
        try:
            return str(ipaddress.ip_network(value, strict=False))
        except ValueError:
            pass
    # A bare ``host:port`` or ``host/path`` — keep only the host.
    value = value.split("/", 1)[0]
    if "@" in value:
        # scp-style / userinfo git remotes (git@github.com:org/repo.git): the
        # network enforcement cares about the host, not the credential.
        value = value.rpartition("@")[2]
    if value.startswith("["):
        # Bracketed bare IPv6, optionally with a port: [2001:db8::1]:8443.
        value = value[1:].partition("]")[0]
    elif ":" in value and not _looks_like_ipv6(value):
        value = value.split(":", 1)[0]
    if set(value) <= {"*", "."}:
        # Pathological wildcard/dot forms ("*", "*.", "*.."): leave them for
        # the dead-pattern check — trailing-dot stripping would collapse the
        # dead ``*.``, into the dangerously broad ``*``.
        return value
    return _normalize_hostname(value)


def _looks_like_ipv6(value: str) -> bool:
    try:
        ipaddress.ip_address(value)
        return isinstance(ipaddress.ip_address(value), ipaddress.IPv6Address)
    except ValueError:
        return value.count(":") > 1


def wildcard_base_domain(pattern: str) -> str:
    """Base domain of a ``*.`` subdomain glob (``*.elice.io`` -> ``elice.io``).

    Returns ``""`` for anything that is not a clean single-level subdomain glob
    (bare ``*``, nested wildcards, empty labels, or a port) so callers never
    widen scope from a malformed pattern.
    """
    value = (pattern or "").strip()
    if not value.startswith("*."):
        return ""
    base = value[2:].rstrip(".").lower()
    if not base or any(c in base for c in "*?:/"):
        return ""
    if any(part == "" for part in base.split(".")):
        return ""
    return base


_HOST_SCOPE_CHARS = frozenset("abcdefghijklmnopqrstuvwxyz0123456789.-*?:")


def _is_dead_pattern(pattern: str) -> bool:
    """True when a normalized pattern can never match a real DNS/IP target.

    Host rules match DNS names by equality, globs match hostnames, CIDRs match
    addresses — patterns with empty labels (``elice..io``, ``*..x``), a bare
    ``*.``, or characters a DNS name / IP literal cannot contain are dead
    weight in the authorization document.
    """
    try:
        ipaddress.ip_network(pattern, strict=False)
        return False
    except ValueError:
        pass
    if not pattern or any(c not in _HOST_SCOPE_CHARS for c in pattern):
        return True
    if pattern.startswith("*."):
        body = pattern[2:]
        return not body or any(part == "" for part in body.split("."))
    if "*" in pattern or "?" in pattern:
        return False
    return any(part == "" for part in pattern.split("."))


def _dedupe_targets(targets: Iterable[str]) -> list[str]:
    seen: dict[str, None] = {}
    for raw in split_scope_targets(targets):
        norm = normalize_scope_target(raw)
        if not norm:
            continue
        if _is_dead_pattern(norm):
            log.warning("dropping RoE target %r: no DNS/IP target can match it", raw)
            continue
        seen.setdefault(norm, None)
    return list(seen)


def build_engagement_roe(
    engagement_name: str,
    targets: Iterable[str],
    out_of_scope: Iterable[str] = (),
) -> dict[str, Any]:
    """Build an always-enforced, machine-enforceable RoE from creation data.

    The engagement-creation inputs *are* the scope: each target becomes an
    in-scope ``ScopeRule`` (host / CIDR / glob auto-detected). Targets are
    normalized mechanically first — embedded lists split, URLs and
    scheme-relative ``//host`` collapse to the hostname, CIDRs canonicalize,
    ``host:port`` authorizes the host on all ports (the RoE is host-scoped),
    hostnames lowercase / lose the DNS trailing dot / IDNA-encode, bracketed
    bare IPv6 drops the brackets, and patterns no real DNS/IP target can match
    are dropped with a warning. The result always enforces — there is no
    audit/warn mode. Raises ``ValueError`` when no usable in-scope target can
    be derived, so an engagement with no scope fails closed instead of running
    unscoped.
    """
    in_scope = _dedupe_targets(targets)
    if not in_scope:
        raise ValueError("engagement RoE requires at least one in-scope target")
    # A wildcard authorizes its matching labels only. An apex is included
    # solely when the operator provided that host as a separate scope target.
    return {
        "engagement_name": engagement_name,
        "machine_enforcement": {
            "in_scope": in_scope,
            "out_of_scope": _dedupe_targets(out_of_scope),
        },
    }


def _normalize_window(start: datetime, end: datetime, path: str) -> tuple[datetime, datetime]:
    if start.utcoffset() is None or end.utcoffset() is None:
        raise ValueError(f"{path} requires start and end with explicit UTC offsets")
    try:
        start, end = start.astimezone(timezone.utc), end.astimezone(timezone.utc)
    except OverflowError as exc:
        raise ValueError(f"{path} endpoints must be representable in UTC") from exc
    if end <= start:
        raise ValueError(f"{path} end must be later than start")
    return start, end


def _parse_iso(value: Any) -> datetime | None:
    if not isinstance(value, str):
        return None
    try:
        parsed = datetime.fromisoformat(value)
        if parsed.utcoffset() is None:
            return None
        return parsed.astimezone(timezone.utc)
    except (ValueError, OverflowError):
        return None


def _parse_windows(items: Any, name: str) -> list[tuple[datetime, datetime]]:
    path = f"machine_enforcement.{name}"
    if not isinstance(items, (list, tuple)):
        raise ValueError(f"{path} must be a list of time intervals")
    windows: list[tuple[datetime, datetime]] = []
    for index, item in enumerate(items):
        start_raw: Any = None
        end_raw: Any = None
        if isinstance(item, dict):
            start_raw = item.get("start")
            end_raw = item.get("end")
        elif isinstance(item, (list, tuple)) and len(item) == 2:
            start_raw, end_raw = item[0], item[1]
        start = _parse_iso(start_raw)
        end = _parse_iso(end_raw)
        if start is None or end is None:
            raise ValueError(
                f"{path}[{index}] requires ISO datetime start and end with explicit UTC offsets"
            )
        windows.append((start, end))
    return windows


@dataclass(frozen=True, slots=True)
class Decision:
    """Outcome of an RoE evaluation."""

    allow: bool
    reason_code: str
    reason_detail: str
    risk: str = "low"
    matched_targets: tuple[str, ...] = field(default_factory=tuple)

    @classmethod
    def allow_default(cls) -> Decision:
        return cls(allow=True, reason_code="OK", reason_detail="no rules matched")

    @classmethod
    def refuse(
        cls,
        code: str,
        detail: str,
        risk: str = "high",
        matched: tuple[str, ...] = (),
    ) -> Decision:
        return cls(
            allow=False,
            reason_code=code,
            reason_detail=detail,
            risk=risk,
            matched_targets=matched,
        )


def matches_domain_glob(pattern: str, candidate: str) -> bool:
    """Match a DNS glob without crossing label boundaries.

    ``*`` matches one or more characters within one label; ``?`` matches
    exactly one non-dot character. A wildcard grants neither its apex nor
    deeper descendants. Additional hosts require their own scope rules.
    """
    regex = re.escape(pattern).replace(r"\*", "[^.]+").replace(r"\?", "[^.]")
    return re.fullmatch(regex, candidate, re.IGNORECASE) is not None


def _glob_match(pattern: str, candidate: str) -> bool:
    return matches_domain_glob(pattern, candidate)


def network_scope_pattern(rule: ScopeRule, *, deny: bool = False) -> str | None:
    pattern = rule.pattern
    if pattern.lower().startswith(("http://", "https://")):
        try:
            parsed = urlsplit(pattern)
            default_port = 443 if parsed.scheme.lower() == "https" else 80
            if (
                rule.kind not in ("auto", "host")
                or not parsed.hostname
                or parsed.username
                or parsed.password
                or (not deny and parsed.path not in ("", "/"))
                or (not deny and parsed.query)
                or (not deny and parsed.fragment)
                or (not deny and parsed.port not in (None, default_port))
            ):
                return None
        except ValueError:
            return None
        pattern = parsed.hostname
    return pattern


def _matches_rule(rule: ScopeRule, target: str, *, deny: bool = False) -> bool:
    pattern = network_scope_pattern(rule, deny=deny)
    if pattern is None:
        return False
    kind = rule.resolved_kind() if pattern == rule.pattern else "host"
    # A trailing dot is DNS-equivalent ("host." resolves identically to
    # "host"), so strip it on BOTH the rule pattern and the target before
    # matching. Without this, the FQDN form (``metadata.google.internal.`` or
    # the IMDS IP ``169.254.169.254.``) slips past the forbidden-destination
    # and out-of-scope deny checks — a verified scope bypass that enabled
    # cloud-credential exfil in enforce mode. The IP case also failed
    # ``ip_address()`` parsing (ValueError -> no match) before the strip.
    norm_target = target.rstrip(".")
    if kind == "cidr":
        try:
            network = ipaddress.ip_network(pattern, strict=False)
            return ipaddress.ip_address(norm_target) in network
        except ValueError:
            return False
    if kind == "domain-glob":
        return _glob_match(pattern.rstrip("."), norm_target)
    return pattern.rstrip(".").lower() == norm_target.lower()


def _sensitive_tld_match(target: str, tlds: tuple[str, ...]) -> str | None:
    """Return the sensitive TLD ``target``'s hostname ends with, else None.

    IP literals have no TLD, so they are never matched. A trailing ``:port``
    is stripped first so ``foo.gov:8443`` is caught.
    """
    host = target.strip().lower()
    if not host:
        return None
    try:
        ipaddress.ip_address(host)
        return None
    except ValueError:
        pass
    base, _, port = host.rpartition(":")
    if base and port.isdigit():
        host = base
    return next((tld for tld in tlds if host.endswith(tld)), None)


def _unconfigured_refusal() -> Decision:
    return Decision.refuse(
        code="ROE_CONFIG_MISSING",
        detail=(
            "machine RoE is not configured (missing, malformed, or empty "
            "plan/roe.json:machine_enforcement); refusing (fail-closed). "
            "Provision an engagement RoE with at least one in_scope target."
        ),
        risk="high",
    )


def evaluate_target(
    target: str,
    rules: MachineEnforcement,
) -> Decision:
    """Evaluate a single target host or IP against the RoE.

    Fail-closed: an unconfigured ruleset, an empty target, and a ruleset
    with no ``in_scope`` allowlist are all refused. There is no allow-all
    default; egress requires an explicit in-scope match.
    """
    if not rules.configured:
        return _unconfigured_refusal()
    if not target or not target.strip():
        return Decision.refuse(
            code="INVALID_TARGET",
            detail="empty target host; refusing egress (fail-closed)",
            risk="high",
        )
    if not rules.in_scope:
        return Decision.refuse(
            code="ROE_CONFIG_MISSING",
            detail=(
                "machine RoE has an empty in_scope allowlist; refusing "
                "target egress (fail-closed). Add at least one authorized "
                "in_scope target to plan/roe.json."
            ),
            risk="high",
        )

    for forbidden in rules.effective_forbidden_destinations():
        if _matches_rule(ScopeRule(pattern=forbidden), target):
            return Decision.refuse(
                code="FORBIDDEN_DESTINATION",
                detail=f"{target!r} matches forbidden destination {forbidden!r}",
                matched=(forbidden,),
            )

    if not rules.allow_sensitive_tlds:
        sensitive = _sensitive_tld_match(target, _DEFAULT_SENSITIVE_TLDS)
        if sensitive is not None:
            return Decision.refuse(
                code="SENSITIVE_TLD",
                detail=(
                    f"{target!r} is on the high-collateral {sensitive!r} TLD; set "
                    f"allow_sensitive_tlds to scope it deliberately"
                ),
                matched=(sensitive,),
                risk="high",
            )

    for rule in rules.out_of_scope:
        if _matches_rule(rule, target, deny=True):
            return Decision.refuse(
                code="OUT_OF_SCOPE",
                detail=f"{target!r} matches out-of-scope entry {rule.pattern!r}",
                matched=(rule.pattern,),
            )

    for rule in rules.in_scope:
        if _matches_rule(rule, target):
            return Decision(
                allow=True,
                reason_code="IN_SCOPE",
                reason_detail=f"{target!r} matches in-scope entry {rule.pattern!r}",
                matched_targets=(rule.pattern,),
            )
    return Decision.refuse(
        code="NOT_IN_SCOPE",
        detail=f"{target!r} matches no in-scope entry",
        risk="medium",
    )


def evaluate_command(
    command: str,
    rules: MachineEnforcement,
) -> Decision:
    """Evaluate a shell command against forbidden-command regexes.

    An unconfigured ruleset refuses: absent RoE must not read as "no
    command is forbidden" for any future gated caller.
    """
    if not rules.configured:
        return _unconfigured_refusal()
    if not command:
        return Decision.allow_default()
    for pattern in rules.forbidden_command_patterns:
        try:
            if re.search(pattern, command):
                return Decision.refuse(
                    code="FORBIDDEN_COMMAND",
                    detail=f"command matched forbidden pattern {pattern!r}",
                    matched=(pattern,),
                )
        except re.error:
            continue
    return Decision.allow_default()


def _within(now: datetime, window: tuple[datetime, datetime]) -> bool:
    start, end = window
    return start <= now < end


def evaluate_time_window(
    now: datetime,
    rules: MachineEnforcement,
) -> Decision:
    if not rules.configured:
        return _unconfigured_refusal()
    if now.utcoffset() is None:
        return Decision.refuse(
            code="INVALID_TIME",
            detail="Time-window evaluation requires a current datetime with an explicit UTC offset",
        )
    for window in rules.blackout_windows:
        if _within(now, window):
            return Decision.refuse(
                code="BLACKOUT_WINDOW",
                detail=(
                    f"{now.isoformat()} falls inside blackout window "
                    f"{window[0].isoformat()}..{window[1].isoformat()}"
                ),
                matched=(f"{window[0].isoformat()}/{window[1].isoformat()}",),
            )

    if rules.authorized_windows:
        for window in rules.authorized_windows:
            if _within(now, window):
                return Decision(
                    allow=True,
                    reason_code="IN_TESTING_WINDOW",
                    reason_detail=(
                        f"{now.isoformat()} is inside authorized window "
                        f"{window[0].isoformat()}..{window[1].isoformat()}"
                    ),
                )
        return Decision.refuse(
            code="OUTSIDE_TESTING_WINDOW",
            detail=f"{now.isoformat()} is outside all authorized testing windows",
            risk="medium",
        )

    return Decision.allow_default()
