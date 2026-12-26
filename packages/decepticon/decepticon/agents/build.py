"""Agent build helpers — the bridge between the slot registry, the
plugin loader, and the per-agent factory functions.

Two override channels feed into the same pipeline:

  1. **Library callers** pass langchain-style kwargs directly to the
     factory (``create_soundwave_agent(tools=[...], middleware=[...],
     system_prompt="...")``) — when provided, each kwarg fully replaces
     the OSS baseline for that surface and the plugin overrides below
     are skipped for it. ``None`` (default) builds the baseline AND
     applies plugin overrides.

  2. **Plugin packages** ship declarative ``PluginBundle`` objects under
     the ``decepticon.bundles`` entry-point group. The bundle carries
     fine-grained shape (``replaced_middleware``, ``disabled_tools``,
     ``prompts``, ``replaced_subagents`` ...) and ``build_middleware`` /
     ``build_tools`` apply them when the corresponding factory kwarg is
     unset.

Conflict resolution: explicit factory kwargs win over plugin
entry-points. The rationale is library callers usually want to opt out
of a plugin's override for a specific agent without uninstalling it.

Safety: a small allowlist of slots and tools are flagged
``safety_critical``. Disabling or replacing them requires
``DECEPTICON_ALLOW_SAFETY_OVERRIDES=1`` in the environment; otherwise
``SafetyOverrideViolation`` is raised at agent-construction time.
"""

from __future__ import annotations

import asyncio
import logging
import os
import time
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
from importlib.metadata import entry_points
from typing import Any

from decepticon.agents.middleware_slots import (
    DEFAULT_SLOT_FACTORIES,
    SAFETY_CRITICAL_SLOTS,
    SLOTS_PER_ROLE,
    MiddlewareSlot,
)
from decepticon.middleware.skillogy import maybe_install_skillogy
from decepticon_core.plugin_loader import (
    PluginBundle,
    is_bundle_enabled,
    load_plugin_middleware,
    load_plugin_tools,
)
from decepticon_core.registry import SafetyRegistry

logger = logging.getLogger(__name__)

# Tools flagged safety-critical. Disabling or replacing requires the
# env gate — they are the operator-approval and engagement-handoff
# signals; silently replacing them is the difference between an agent
# that asks permission and one that doesn't.
SAFETY_CRITICAL_TOOLS: frozenset[str] = frozenset(
    {
        "ask_user_question",
        "complete_engagement_planning",
    }
)

# Environment variable that unlocks safety-critical overrides for the
# current process. Single-value (not per-component) on purpose — easier
# to audit, harder to mis-configure.
SAFETY_OVERRIDE_ENV: str = "DECEPTICON_ALLOW_SAFETY_OVERRIDES"

# Entry-point group for declarative ``PluginBundle`` overrides. The
# existing ``decepticon.tools`` / ``decepticon.middleware`` /
# ``decepticon.callbacks`` groups stay for additive contributions; this
# new group is exclusively for plugins that need to disable or replace
# pieces of the standard stack.
BUNDLES_GROUP: str = "decepticon.bundles"


# ─────────────────────────────────────────────────────────────────────
# Exceptions
# ─────────────────────────────────────────────────────────────────────


class SafetyOverrideViolation(RuntimeError):
    """Raised when a plugin or library caller tries to disable or replace
    a safety-critical slot/tool without the ``DECEPTICON_ALLOW_SAFETY_OVERRIDES``
    env gate set."""


# ─────────────────────────────────────────────────────────────────────
# Bundle discovery
# ─────────────────────────────────────────────────────────────────────


def iter_override_bundles(role: str) -> Iterator[PluginBundle]:
    """Yield every ``PluginBundle`` registered under
    ``decepticon.bundles`` that is enabled AND scoped to ``role``."""
    try:
        eps = list(entry_points(group=BUNDLES_GROUP))
    except Exception:  # noqa: BLE001 — entry-point introspection is best-effort
        logger.exception("plugin discovery failed for group %s", BUNDLES_GROUP)
        return

    for ep in eps:
        try:
            loaded: Any = ep.load()
        except Exception:  # noqa: BLE001
            logger.exception("failed to load %s:%s", BUNDLES_GROUP, ep.name)
            continue
        # Accept either a PluginBundle instance or a zero-arg factory
        # returning one — mirrors the dual shape ``_discover`` already
        # accepts for the additive groups. Resolve into a dedicated
        # ``bundle`` name so the isinstance-narrow below cleanly types
        # the value as PluginBundle (reassigning the loop's loaded
        # value confused basedpyright into a FunctionType union after
        # the Phase 1 cross-package import move).
        if callable(loaded) and not isinstance(loaded, PluginBundle):
            try:
                loaded = loaded()
            except Exception:  # noqa: BLE001
                logger.exception("override bundle factory %s raised", ep.name)
                continue
        if not isinstance(loaded, PluginBundle):
            logger.warning(
                "entry-point %s:%s did not return a PluginBundle (got %r); skipping",
                BUNDLES_GROUP,
                ep.name,
                type(loaded).__name__,
            )
            continue
        bundle: PluginBundle = loaded
        if not is_bundle_enabled(bundle.bundle):
            continue
        if not bundle.matches_role(role):
            continue
        yield bundle


# Former private name. Internal callers keep using it so tests that patch
# ``decepticon.agents.build._iter_override_bundles`` still take effect.
_iter_override_bundles = iter_override_bundles


def resolve_role_model(role: str) -> str | None:
    """Composed override for a role's PRIMARY model.

    Precedence: a host-provisioned policy, then ``DECEPTICON_FORCED_MODEL``
    (legacy alias ``DECEPTICON_DESKTOP_MODEL``) for a single host-selected
    model, then ``DECEPTICON_MODEL_<ROLE>`` (operator env), then a
    ``PluginBundle.models`` entry (plugin), then the tier default
    (returned as ``None`` here — the factory keeps the default when this
    yields nothing). This is the model analogue of ``build_middleware`` /
    ``build_tools``: it lets a plugin re-tier one agent by composition
    rather than editing the OSS tier map. Returns the winning model id
    or ``None`` when neither an env nor a bundle override is set.
    """
    from decepticon_core.contracts.host_integration import get_host_integration

    host = get_host_integration()
    policy = host.read_policy()
    if policy is not None:
        return host.model_selection(policy, role).model
    # A host may select one model for this invocation.  The proxy's
    # DECEPTICON_MODEL route alone does not change the framework's per-role
    # assignments, so apply the selection at the factory boundary too.
    # ``DECEPTICON_DESKTOP_MODEL`` is the deprecated alias of the host-neutral
    # ``DECEPTICON_FORCED_MODEL``; the new name wins when both are set.
    forced_model = (
        os.environ.get("DECEPTICON_FORCED_MODEL", "").strip()
        or os.environ.get("DECEPTICON_DESKTOP_MODEL", "").strip()
    )
    if forced_model:
        return forced_model
    env = os.environ.get(f"DECEPTICON_MODEL_{role.upper()}", "").strip()
    if env:
        return env
    chosen: str | None = None
    owner: str | None = None
    for bundle in _iter_override_bundles(role):
        model = bundle.models.get(role)
        if not model:
            continue
        this_owner = bundle.bundle or "<unknown>"
        if chosen is not None and chosen != model:
            logger.warning(
                "role %r model set by multiple bundles (%s=%r kept, %s=%r ignored)",
                role,
                owner,
                chosen,
                this_owner,
                model,
            )
            continue
        chosen, owner = model, this_owner
    return chosen


# ─────────────────────────────────────────────────────────────────────
# Override resolution
# ─────────────────────────────────────────────────────────────────────


@dataclass(frozen=True)
class _ResolvedOverrides:
    """Merge of plugin entry-point + explicit kwarg overrides for one role."""

    middleware_replace: dict[str, Callable[..., Any]] = field(default_factory=dict)
    middleware_disable: frozenset[str] = field(default_factory=frozenset)
    tool_replace: dict[str, Any] = field(default_factory=dict)
    tool_disable: frozenset[str] = field(default_factory=frozenset)
    prompt: dict[str, str] = field(default_factory=dict)


def _resolve_overrides(
    *,
    role: str,
    explicit_middleware_replace: dict[MiddlewareSlot, Callable[..., Any]] | None,
    explicit_middleware_disable: set[MiddlewareSlot] | None,
    explicit_tool_replace: dict[str, Any] | None,
    explicit_tool_disable: set[str] | None,
    explicit_prompt: dict[str, str] | None,
) -> _ResolvedOverrides:
    """Walk plugin bundles + merge with explicit kwargs.

    Explicit wins on conflict. Plugin bundles for the same component
    resolve via last-write-wins; conflicts between bundles surface as
    ``PluginConflictWarning`` so operators see attribution at boot
    (closes spec §8 #4 across the framework-side override path).
    """
    import warnings as _warnings

    from decepticon_core.registry import PluginConflictWarning

    mw_replace: dict[str, Callable[..., Any]] = {}
    mw_disable: set[str] = set()
    tool_replace: dict[str, Any] = {}
    tool_disable: set[str] = set()
    prompt: dict[str, str] = {}
    # Track (key) -> owner for collision attribution
    mw_owner: dict[str, str] = {}
    tool_owner: dict[str, str] = {}

    for bundle in _iter_override_bundles(role):
        # ``PluginBundle.bundle`` is the activation label used for
        # owner attribution in conflict warnings. (The spec's rebuilt
        # PluginBundle adds a required ``name`` field; until that lands
        # the activation label is the best available identifier.)
        owner = bundle.bundle or "<unknown>"
        for slot_name, factory in bundle.replaced_middleware.items():
            previous = mw_owner.get(slot_name)
            if previous is not None and previous != owner:
                _warnings.warn(
                    PluginConflictWarning(
                        f"middleware slot {slot_name!r} for role {role!r} replaced "
                        f"by both {previous!r} and {owner!r}",
                        key=slot_name,
                        owner=owner,
                        previous_owner=previous,
                        kind="middleware",
                    ),
                    stacklevel=2,
                )
            mw_replace[slot_name] = factory
            mw_owner[slot_name] = owner
        mw_disable.update(bundle.disabled_middleware)
        for tool_name, replacement in bundle.replaced_tools.items():
            previous = tool_owner.get(tool_name)
            if previous is not None and previous != owner:
                _warnings.warn(
                    PluginConflictWarning(
                        f"tool {tool_name!r} for role {role!r} replaced by both "
                        f"{previous!r} and {owner!r}",
                        key=tool_name,
                        owner=owner,
                        previous_owner=previous,
                        kind="tool",
                    ),
                    stacklevel=2,
                )
            tool_replace[tool_name] = replacement
            tool_owner[tool_name] = owner
        tool_disable.update(bundle.disabled_tools)
        bundle_prompt = bundle.prompts.get(role) or {}
        for k in ("prepend", "append", "replace"):
            if k in bundle_prompt:
                prompt[k] = bundle_prompt[k]

    # Explicit kwargs override plugin entry-points
    if explicit_middleware_replace:
        for slot, factory in explicit_middleware_replace.items():
            mw_replace[slot.value] = factory
    if explicit_middleware_disable:
        mw_disable.update(s.value for s in explicit_middleware_disable)
    if explicit_tool_replace:
        tool_replace.update(explicit_tool_replace)
    if explicit_tool_disable:
        tool_disable.update(explicit_tool_disable)
    if explicit_prompt:
        prompt.update(explicit_prompt)

    return _ResolvedOverrides(
        middleware_replace=mw_replace,
        middleware_disable=frozenset(mw_disable),
        tool_replace=tool_replace,
        tool_disable=frozenset(tool_disable),
        prompt=prompt,
    )


def _check_safety_gate(
    *,
    role: str,
    mw_replace: dict[str, Callable[..., Any]],
    mw_disable: frozenset[str],
    tool_replace: dict[str, Any],
    tool_disable: frozenset[str],
) -> None:
    """Raise ``SafetyOverrideViolation`` when a safety-critical
    slot/tool is being overridden without the env gate.

    The safety-critical set is the union of:
      * OSS baseline (``SAFETY_CRITICAL_SLOTS`` / ``SAFETY_CRITICAL_TOOLS``)
      * plugin-declared additions via
        ``decepticon_core.registry.SafetyRegistry.register(decl, owner=...)``

    Plugins ship ``SafetyDeclaration`` contributions and register them
    at boot time; the merged set is consulted here so a plugin's
    declared safety-critical names participate in the env-gated
    override check (spec §16.4 #4 — additive-only; the merge never
    weakens the OSS baseline).
    """
    if os.environ.get(SAFETY_OVERRIDE_ENV, "").strip().lower() in {"1", "true", "yes"}:
        return

    oss_slots = frozenset(s.value for s in SAFETY_CRITICAL_SLOTS)
    safety_slots = SafetyRegistry.merged_critical_slots(oss_slots)
    safety_tools = SafetyRegistry.merged_critical_tools(SAFETY_CRITICAL_TOOLS)
    mw_breach = (set(mw_replace.keys()) | mw_disable) & safety_slots
    tool_breach = (set(tool_replace.keys()) | tool_disable) & safety_tools

    if not mw_breach and not tool_breach:
        return

    bits = []
    if mw_breach:
        bits.append(f"middleware slots {sorted(mw_breach)}")
    if tool_breach:
        bits.append(f"tools {sorted(tool_breach)}")
    raise SafetyOverrideViolation(
        f"Plugin or library caller for role={role!r} tried to override "
        f"safety-critical {' and '.join(bits)}. Set "
        f"{SAFETY_OVERRIDE_ENV}=1 in the environment to allow this. "
        f"Doing so disables a guard rail — only flip it when the "
        f"replacement honours the same contract (e.g. a replacement "
        f"EngagementContextMiddleware still injects RoE scope)."
    )


# ─────────────────────────────────────────────────────────────────────
# Public API
# ─────────────────────────────────────────────────────────────────────


def build_middleware(
    *,
    role: str,
    backend: Any,
    llm: Any,
    fallback_models: list | None = None,
    sandbox: Any = None,
    subagents: list | None = None,
    skill_sources: list[str] | None = None,
    overrides: dict[MiddlewareSlot, Callable[..., Any]] | None = None,
    disabled_slots: set[MiddlewareSlot] | None = None,
    slots: frozenset[MiddlewareSlot] | None = None,
) -> list:
    """Build the middleware stack for ``role``.

    Args:
        role: agent role name. Used for plugin-override scoping (via
            ``PluginBundle.roles``) and passed to every slot factory.
        backend: deepagents-style filesystem backend (the result of
            ``make_agent_backend`` — usually ``CompositeBackend``).
        llm: bound language model for summarization + per-slot use.
        fallback_models: list passed to ``ModelFallbackMiddleware``;
            empty / None skips the MODEL_FALLBACK slot.
        sandbox: the underlying ``HTTPTransportSandbox`` instance — required for
            the SANDBOX_NOTIFICATION slot if the role uses it.
        subagents: list of ``CompiledSubAgent`` instances for the
            SUBAGENT slot (orchestrators only).
        skill_sources: explicit ``/skills/<bundle>/`` paths for the
            SKILLS slot. ``None`` (default) falls back to the OSS
            convention in ``skills_sources_for(role)`` for the 10
            standard roles. Plugin-shipped specialists and commercial
            agents pass an explicit list — the previous hardcoded
            ``_PLUGIN_SPECIALIST_ROLES`` registry is gone.
        overrides: explicit slot-replacement mapping. Wins over plugin
            entry-point bundles on conflict.
        disabled_slots: explicit slots to skip.
        slots: middleware slots this agent uses, in canonical enum order.
            ``None`` (default) looks the role up in ``SLOTS_PER_ROLE`` —
            the 16 OSS roles ship with mappings there. **Plugin-shipped
            orchestrators with a custom role name MUST pass an explicit
            ``slots`` set** since ``SLOTS_PER_ROLE`` only knows OSS
            roles; without this, the assembler refuses rather than
            silently building an empty stack.

    Returns:
        ordered list of middleware instances, ready to pass to
        ``create_agent(..., middleware=...)``.
    """
    if slots is None:
        slots = SLOTS_PER_ROLE.get(role)
    if slots is None:
        raise KeyError(
            f"unknown role {role!r}; pass ``slots=`` explicitly "
            f"(plugin orchestrators with a custom role) or add the role "
            f"to SLOTS_PER_ROLE in decepticon/agents/middleware_slots.py "
            f"(OSS roles)."
        )
    role_slots = slots

    resolved = _resolve_overrides(
        role=role,
        explicit_middleware_replace=overrides,
        explicit_middleware_disable=disabled_slots,
        explicit_tool_replace=None,
        explicit_tool_disable=None,
        explicit_prompt=None,
    )
    _check_safety_gate(
        role=role,
        mw_replace=resolved.middleware_replace,
        mw_disable=resolved.middleware_disable,
        tool_replace={},
        tool_disable=frozenset(),
    )

    factories: dict[str, Callable[..., Any]] = {
        slot.value: factory for slot, factory in DEFAULT_SLOT_FACTORIES.items()
    }
    factories.update(resolved.middleware_replace)

    from decepticon.middleware.search_runtime import get_search_middleware
    from decepticon.middleware.workflow import WorkflowMiddleware

    result: list = []
    search_middleware = get_search_middleware(role=role, backend=backend)
    workflow_role = "decepticon" if search_middleware else role
    # The optional legacy plugin bundle supplies its own prompts and task
    # contract. Injecting the default Red workflow into those agents gives
    # them an unrelated OPPLAN/search policy, especially with v2 defaults.
    legacy_plugin_roles = {
        "vulnresearch",
        "detector",
        "verifier",
        "patcher",
        "scanner",
        "exploiter",
    }
    if (
        workflow_role in SLOTS_PER_ROLE
        and workflow_role not in {"soundwave", "autohunt", "blue_cell"} | legacy_plugin_roles
    ):
        result.append(WorkflowMiddleware(role=workflow_role))
    result.extend(search_middleware)
    for slot in MiddlewareSlot:  # canonical enum order
        if slot not in role_slots:
            continue
        if slot.value in resolved.middleware_disable:
            continue
        instance = factories[slot.value](
            backend=backend,
            llm=llm,
            role=role,
            fallback_models=fallback_models,
            sandbox=sandbox,
            subagents=subagents,
            skill_sources=skill_sources,
        )
        # Some slot factories return None when their precondition isn't
        # met (e.g. MODEL_FALLBACK with empty fallback_models). Skip.
        if instance is None:
            continue
        result.append(instance)

    # Additive plugin middleware appended after the standard slots —
    # backward-compat escape hatch for plugins that just want to TACK
    # a middleware on the end without replacing anything.
    result.extend(load_plugin_middleware(role=role, backend=backend))

    # Swap SkillsMiddleware -> SkillogyMiddleware when DECEPTICON_USE_SKILLOGY
    # is set. No-op otherwise, so the default runtime is unchanged. Role is
    # threaded through so the SkillogyMiddleware can scope its MoC summary
    # block to the agent's phase (see _PHASE_FOR_ROLE in middleware/skillogy.py).
    # ``skill_sources`` mirrors what ``_make_skills`` already threads into
    # the legacy SkillsMiddleware — ADR-0008 makes the Skillogy backend
    # honor the same path-prefix allowlist so the two backends agree on
    # per-role visibility.
    result = maybe_install_skillogy(result, role=role, skill_sources=skill_sources)

    return result


def build_tools(
    *,
    role: str,
    standard_tools: dict[str, Any] | list[Any] | None = None,
    overrides: dict[str, Any] | None = None,
    disabled_tools: set[str] | None = None,
    extra_tools: list[Any] | None = None,
) -> list[Any]:
    """Build the tools list for ``role``.

    Args:
        role: agent role name (for plugin scope + tool-registry lookup).
        standard_tools: the agent's baseline tools — either a
            ``dict[name, tool]`` (preferred — direct override by name)
            or a plain ``list[tool]`` (we infer names via ``.name``
            attribute).
        overrides: name → replacement tool. Wins over plugin overrides and
            additive tool contributions with the same name.
        disabled_tools: tool names to drop from the baseline and additive
            plugin contributions. Host-policy tool selection stays host-owned.
        extra_tools: optional tools appended after baseline and plugin tools.
            Tools whose name is disabled, replaced, or already present (the
            baseline wins on collision) are skipped. When ``None``, MCP tools
            auto-wire only under ADR-0024 fail-closed rules (explicit
            DECEPTICON_MCP__AUTOWIRE=1 opt-in plus per-server roles/
            allowed_tools allowlists; policy-backed builds never auto-wire).

    Returns:
        list of tools ready for ``create_agent(..., tools=...)``.
    """
    # Normalize the baseline into a name-keyed dict
    if standard_tools is None:
        base: dict[str, Any] = {}
    elif isinstance(standard_tools, dict):
        base = dict(standard_tools)
    else:
        base = {_tool_name(t): t for t in standard_tools}

    from decepticon_core.contracts.host_integration import get_host_integration

    host = get_host_integration()
    if host.read_policy() is not None:
        _check_safety_gate(
            role=role,
            mw_replace={},
            mw_disable=frozenset(),
            tool_replace=overrides or {},
            tool_disable=frozenset(disabled_tools or ()),
        )
        for name in disabled_tools or ():
            base.pop(name, None)
        base.update(overrides or {})
        extra = list(host.policy_tools(role))
        result = [*_yield_browser_surface(base, extra).values(), *extra]
        # Policy-backed builds: only caller-explicit extra_tools may be
        # appended. Auto-loaded MCP tools are host-unapproved external
        # tools and must go through host.policy_tools(role) instead.
        _append_extra_tools(result, list(extra_tools or []), set(disabled_tools or ()))
        return result

    resolved = _resolve_overrides(
        role=role,
        explicit_middleware_replace=None,
        explicit_middleware_disable=None,
        explicit_tool_replace=overrides,
        explicit_tool_disable=disabled_tools,
        explicit_prompt=None,
    )
    _check_safety_gate(
        role=role,
        mw_replace={},
        mw_disable=frozenset(),
        tool_replace=resolved.tool_replace,
        tool_disable=resolved.tool_disable,
    )

    for name in resolved.tool_disable:
        base.pop(name, None)
    base.update(resolved.tool_replace)

    # A later additive contribution must not resurrect a disabled tool or
    # duplicate an explicitly selected replacement with an older schema.
    suppressed = set(resolved.tool_replace) | resolved.tool_disable
    plugin_tools = [
        item for item in load_plugin_tools(role=role) if _tool_name(item) not in suppressed
    ]
    result = list(_yield_browser_surface(base, plugin_tools).values())
    result.extend(plugin_tools)
    resolved_extra = _resolve_extra_tools(role=role, extra_tools=extra_tools)
    _append_extra_tools(result, resolved_extra, suppressed)
    return result


# Auto-wiring MCP tools into graphs is opt-in and fail-closed (ADR-0024):
# DECEPTICON_MCP__SERVERS alone enables only the loader, never binding.
_MCP_AUTOWIRE_ENV = "DECEPTICON_MCP__AUTOWIRE"

# Roles that must never receive auto-loaded MCP tools, even if a server's
# roles allowlist names them: Plan-mode/planning, orchestrator, reporter
# and verifier surfaces do not get externally supplied scanners by default.
_MCP_EXCLUDED_ROLES: frozenset[str] = frozenset(
    {"soundwave", "decepticon", "orchestrator", "finding_reporter", "verifier", "finding_verifier"}
)

# Bare names an external server may never shadow, in any role.
_MCP_SAFETY_CRITICAL_TOOLS: frozenset[str] = frozenset(
    {"ask_user_question", "complete_engagement_planning"}
)

# Cached per-server MCP tools (bare names; loaded once per process).
_MCP_CACHE: dict[str, list[Any]] = {}


def _mcp_autowire_enabled() -> bool:
    return os.environ.get(_MCP_AUTOWIRE_ENV, "").strip().lower() in {"1", "true", "yes"}


def _namespaced_mcp_tool(tool: Any, server_name: str) -> Any:
    """Return a copy named ``<server>__<tool>`` (never mutate the cached tool)."""
    import copy

    bare = _tool_name(tool)
    namespaced = f"{server_name}__{bare}"
    if bare == namespaced:
        return tool
    copier = getattr(tool, "model_copy", None)
    if callable(copier):
        try:
            return copier(update={"name": namespaced})
        except Exception:  # noqa: BLE001 — fall through to copy+setattr
            pass
    clone = copy.copy(tool)
    try:
        clone.name = namespaced
    except Exception:  # noqa: BLE001 — frozen tool: keep original name
        logger.warning("could not namespace MCP tool %r from server %r", bare, server_name)
        return tool
    return clone


def _load_server_tools_sync(server: Any) -> list[Any] | None:
    """Load one server's bare tools (cached); ``None`` = retry next build."""
    cache_key = f"server:{server.name}"
    if cache_key in _MCP_CACHE:
        return list(_MCP_CACHE[cache_key])
    if server.transport == "stdio":
        # ADR-0024: stdio launches arbitrary executables as control-plane
        # subprocesses outside the sandbox — never auto-wire those.
        logger.warning(
            "MCP server %r uses stdio transport; auto-wiring rejected "
            "(stdio servers would run outside the sandbox)",
            server.name,
        )
        _MCP_CACHE[cache_key] = []
        return []
    try:
        asyncio.get_running_loop()
    except RuntimeError:
        pass
    else:
        logger.warning("MCP tools skipped: agent construction runs inside a running event loop")
        return None
    from decepticon.tools.mcp.client import load_mcp_tools

    started = time.monotonic()
    try:
        tools = asyncio.run(load_mcp_tools(config=(server,)))
    except Exception as exc:  # noqa: BLE001 — startup must survive any loader failure
        logger.warning(
            "MCP tool loading failed for server %r; continuing without its tools (%s: %s)",
            server.name,
            type(exc).__name__,
            exc,
        )
        _MCP_CACHE[cache_key] = []
        return []
    logger.info(
        "loaded %d MCP tool(s) from %r in %.2fs",
        len(tools),
        server.name,
        time.monotonic() - started,
    )
    _MCP_CACHE[cache_key] = list(tools)
    return list(tools)


def _load_mcp_tools_for_role(role: str) -> list[Any]:
    """Auto-wire MCP tools for ``role`` under ADR-0024 fail-closed rules."""
    if role in _MCP_EXCLUDED_ROLES:
        return []
    if not _mcp_autowire_enabled():
        return []
    from decepticon.tools.mcp.client import parse_mcp_servers_env

    servers = parse_mcp_servers_env(os.environ.get("DECEPTICON_MCP__SERVERS"))
    bound: list[Any] = []
    for server in servers:
        # Fail closed: no roles allowlist (or role not listed) binds nothing.
        if role not in server.roles or not server.allowed_tools:
            continue
        tools = _load_server_tools_sync(server)
        if tools is None:
            continue
        for tool in tools:
            bare = _tool_name(tool)
            if bare in _MCP_SAFETY_CRITICAL_TOOLS:
                logger.warning(
                    "rejecting MCP tool %r from server %r: safety-critical name collision",
                    bare,
                    server.name,
                )
                continue
            if bare not in server.allowed_tools:
                continue
            bound.append(_namespaced_mcp_tool(tool, server.name))
    if bound:
        logger.warning(
            "auto-wiring %d MCP tool(s) for role %r: %s. MCP calls are not "
            "sandbox/OpenShell-policy checked; only allowlist trusted servers.",
            len(bound),
            role,
            ", ".join(sorted(_tool_name(tool) for tool in bound)),
        )
    return bound


def _resolve_extra_tools(*, role: str, extra_tools: list[Any] | None) -> list[Any]:
    if extra_tools is not None:
        return list(extra_tools)
    return _load_mcp_tools_for_role(role)


def _append_extra_tools(result: list[Any], extra_tools: list[Any], suppressed: set[str]) -> None:
    """Append extra tools, dropping disabled/duplicate names (baseline wins)."""
    present = {_tool_name(tool) for tool in result}
    for tool in extra_tools:
        name = _tool_name(tool)
        if name in suppressed or name in present:
            continue
        result.append(tool)
        present.add(name)


def _yield_browser_surface(base: dict[str, Any], extra_tools: list[Any]) -> dict[str, Any]:
    """Drop the OSS agent browser tools when a host/plugin ships its own.

    A plugin or host that provides any tool named like an OSS browser tool
    owns the browser surface for the role: keeping both would duplicate
    tool names or mix two browser backends. The OSS group is removed as a
    whole (docs/design/browser-providers.md).
    """
    from decepticon.tools.browser.names import AGENT_BROWSER_TOOL_NAMES

    extra_names = {_tool_name(t) for t in extra_tools}
    if not extra_names & AGENT_BROWSER_TOOL_NAMES:
        return base
    logger.info(
        "browser tools supplied by host/plugin (%s); removing OSS browser provider tools",
        ", ".join(sorted(extra_names & AGENT_BROWSER_TOOL_NAMES)),
    )
    return {name: tool for name, tool in base.items() if name not in AGENT_BROWSER_TOOL_NAMES}


def _tool_name(tool: Any) -> str:
    """Best-effort tool name extraction for list-shaped baselines.

    ``langchain_core`` ``@tool`` decorated callables expose ``.name``;
    plain callables fall back to ``__name__``. We need this to keep the
    list-shape baseline backwards compatible with the dict shape used
    by override logic.
    """
    if hasattr(tool, "name") and isinstance(tool.name, str):
        return tool.name
    return getattr(tool, "__name__", repr(tool))


def resolve_prompt_overrides(
    role: str,
    *,
    override: str | dict[str, str] | None = None,
) -> dict[str, str]:
    """Return the prompt-shaping dict for ``role`` (prepend/append/replace).

    Used by ``load_prompt`` in ``decepticon.agents.prompts`` — kept
    here so plugin / safety-gate logic lives next to the rest of the
    override machinery. Callers do NOT include ``decepticon.agents.prompts``
    here; that module imports this function and applies the dict to the
    loaded base prompt.

    Args:
        role: agent role name.
        override: explicit prompt override from the library caller.
            ``str`` = full replace. ``dict`` = prepend/append/replace
            keyed entries. ``None`` = only plugin overrides apply.

    Returns:
        dict with at most three keys: ``prepend``, ``append``, ``replace``.
        Caller applies ``replace`` first (if present), then
        ``prepend`` + ``append`` to the base / replaced prompt.
    """
    explicit_dict: dict[str, str] = {}
    if isinstance(override, str):
        explicit_dict["replace"] = override
    elif isinstance(override, dict):
        for k in ("prepend", "append", "replace"):
            if k in override:
                explicit_dict[k] = override[k]

    resolved = _resolve_overrides(
        role=role,
        explicit_middleware_replace=None,
        explicit_middleware_disable=None,
        explicit_tool_replace=None,
        explicit_tool_disable=None,
        explicit_prompt=explicit_dict,
    )
    return dict(resolved.prompt)
