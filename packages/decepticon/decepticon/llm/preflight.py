"""Model configuration diagnostics for ``decepticon-cli auth doctor``.

Telemetry showed ~36% of installs never received a first LLM response,
with the LM Studio placeholder model as the largest single group: an
unconfigured install resolved to a placeholder model and only failed
when the first request hit the provider. Placeholder exclusion in
``decepticon_core.types.llm`` / ``factory`` now keeps such values out
of the chain entirely; ``auth doctor`` additionally checks:

- no usable method at all → actionable error instead of a 401 cascade;
- an explicitly chosen (or sole) local provider whose server is down
  or whose configured model is not loaded → error naming the actual
  loaded models, distinguishing "server unreachable" from "model not
  loaded";
- a fallback-only local provider that fails validation → warning, so
  a healthy primary is never blocked by a stale fallback entry.

Set ``DECEPTICON_SKIP_MODEL_PREFLIGHT=1`` to bypass endpoint checks
(offline CI, air-gapped shells). Structural placeholder exclusion
cannot be bypassed.

``require_callable_model_route`` is the execution gate: graph import
may still construct models without credentials, but the first payload
or ``llm.call`` refuses an empty/placeholder model id or a process
with no usable provider.
"""

from __future__ import annotations

import os
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field

import httpx

from decepticon_core.types.llm import AuthMethod, is_placeholder_value, qualify_custom_openai_model
from decepticon_core.utils.logging import get_logger

log = get_logger("llm.preflight")

SKIP_ENV = "DECEPTICON_SKIP_MODEL_PREFLIGHT"
_DEFAULT_TIMEOUT_SECONDS = 2.0

# method -> (label, base env, model env, default base, default model)
_LOCAL_PROVIDERS: dict[AuthMethod, tuple[str, str, str, str, str]] = {
    AuthMethod.LMSTUDIO_LOCAL: (
        "LM Studio",
        "LMSTUDIO_API_BASE",
        "LMSTUDIO_MODEL",
        "http://host.docker.internal:1234/v1",
        "qwen2.5-coder-7b-instruct",
    ),
    AuthMethod.OLLAMA_LOCAL: (
        "Ollama",
        "OLLAMA_API_BASE",
        "OLLAMA_MODEL",
        "http://host.docker.internal:11434",
        "llama3.2",
    ),
}


class ModelPreflightError(RuntimeError):
    """Raised when doctor cannot confirm a callable model configuration."""


@dataclass(slots=True)
class PreflightReport:
    """Outcome of :func:`preflight_model_configuration`."""

    checked_methods: list[AuthMethod] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)
    discovered_models: dict[str, list[str]] = field(default_factory=dict)


def _models_url(method: AuthMethod, base: str) -> str:
    base = base.rstrip("/")
    if method == AuthMethod.LMSTUDIO_LOCAL:
        return f"{base}/models" if base.endswith("/v1") else f"{base}/v1/models"
    # Ollama native API; tolerate an OpenAI-compatible /v1 suffix.
    if base.endswith("/v1"):
        base = base[: -len("/v1")]
    return f"{base}/api/tags"


def discover_local_models(
    method: AuthMethod,
    base: str,
    *,
    timeout: float = _DEFAULT_TIMEOUT_SECONDS,
    transport: httpx.BaseTransport | None = None,
) -> list[str]:
    """Return model ids loaded on a local server.

    Raises ``httpx.HTTPError`` when the server cannot be reached or
    answers with an error status — callers distinguish that from an
    empty/mismatched model list.
    """
    url = _models_url(method, base)
    with httpx.Client(timeout=timeout, transport=transport) as client:
        response = client.get(url)
        response.raise_for_status()
        payload = response.json()
    if method == AuthMethod.LMSTUDIO_LOCAL:
        entries = payload.get("data") or []
        return [str(e["id"]) for e in entries if isinstance(e, dict) and e.get("id")]
    entries = payload.get("models") or []
    return [str(e["name"]) for e in entries if isinstance(e, dict) and e.get("name")]


def validate_local_model(
    method: AuthMethod,
    *,
    base: str,
    model: str,
    timeout: float = _DEFAULT_TIMEOUT_SECONDS,
    transport: httpx.BaseTransport | None = None,
) -> list[str]:
    """Validate ``model`` against the local server's loaded models.

    Returns the loaded model list on success. Raises
    :class:`ModelPreflightError` distinguishing server-unreachable
    from model-not-loaded; when exactly one model is loaded the
    message names it as the value to configure (auto-select hint for
    onboarding surfaces).
    """
    label = _LOCAL_PROVIDERS[method][0]
    try:
        loaded = discover_local_models(method, base, timeout=timeout, transport=transport)
    except (httpx.HTTPError, ValueError) as exc:
        raise ModelPreflightError(
            f"{label} server is not reachable at {base} ({exc.__class__.__name__}). "
            f"Start the {label} server or fix the base URL, then retry. "
            "Run `decepticon onboard` to reconfigure."
        ) from exc
    if model in loaded:
        return loaded
    if len(loaded) == 1:
        hint = f"Only one model is loaded: {loaded[0]!r} — configure that model id."
    elif loaded:
        hint = f"Loaded models: {', '.join(loaded)}."
    else:
        hint = f"No models are loaded on the {label} server; load one first."
    raise ModelPreflightError(
        f"{label} model {model!r} is not loaded on the server at {base}. {hint} "
        "Run `decepticon onboard` to select a loaded model."
    )


_NO_PROVIDER_MESSAGE = (
    "No usable model provider is configured. Enter at least one model "
    "API key, sign in to a subscription, or select a model that is "
    "actually loaded in a local server (LM Studio/Ollama). Run "
    "`decepticon onboard` to configure one, or set a non-placeholder "
    "credential in ~/.decepticon/.env. "
    "Placeholder values from the stock template do not count as configured."
)
_CUSTOM_OPENAI_MODEL_MESSAGE = (
    "CUSTOM_OPENAI_MODEL is missing. Set it to a model id your custom "
    "endpoint actually serves. A custom gateway is not assumed to provide "
    "any default model. Run `decepticon onboard` to configure the custom "
    "OpenAI endpoint, or set CUSTOM_OPENAI_MODEL in ~/.decepticon/.env."
)


def _custom_openai_missing_model(environ: Mapping[str, str] | None = None) -> bool:
    env = os.environ if environ is None else environ
    base = env.get("CUSTOM_OPENAI_API_BASE", "").strip()
    key = env.get("CUSTOM_OPENAI_API_KEY", "").strip()
    model = env.get("CUSTOM_OPENAI_MODEL", "").strip()
    return bool(
        base
        and key
        and not is_placeholder_value(base)
        and not is_placeholder_value(key)
        and qualify_custom_openai_model(model) is None
    )


# Factory binds this on import. preflight must not import factory:
# factory already reaches agents.build, and middleware imports this module.
_AUTH_INVENTORY: Callable[[], object] | None = None


def bind_auth_inventory(inventory_fn: Callable[[], object]) -> None:
    """Register the factory inventory reader used by the execution gate."""
    global _AUTH_INVENTORY
    _AUTH_INVENTORY = inventory_fn


def _resolved_inventory(inventory_fn: Callable[[], object] | None = None) -> object:
    loader = inventory_fn or _AUTH_INVENTORY
    if loader is None:
        raise ModelPreflightError(_NO_PROVIDER_MESSAGE)
    return loader()


def require_callable_model_route(
    model: str | None,
    *,
    require_provider: bool = True,
) -> None:
    """Refuse an empty, blank, or placeholder model before any LLM request.

    ``require_provider`` also demands that ``auth_inventory()`` resolved
    at least one real method. Graph constructors keep the import-time
    all-API fallback so modules stay loadable; this gate is what stops
    that fallback from becoming a 401 retry loop.
    """
    name = "" if model is None else model.strip()
    slug = name.split("/", 1)[1] if "/" in name else name
    if not name or is_placeholder_value(name) or is_placeholder_value(slug):
        if (
            require_provider
            and not getattr(_resolved_inventory(), "any_active", False)
            and _custom_openai_missing_model()
        ):
            raise ModelPreflightError(_CUSTOM_OPENAI_MODEL_MESSAGE)
        shown = name or "<empty>"
        raise ModelPreflightError(
            f"Model {shown!r} is missing or a placeholder, not a configured "
            "model. Run `decepticon onboard` to select a provider and a real "
            "model id, or set the matching *_MODEL value in ~/.decepticon/.env."
        )
    if not require_provider:
        return
    if not getattr(_resolved_inventory(), "any_active", False):
        if _custom_openai_missing_model():
            raise ModelPreflightError(_CUSTOM_OPENAI_MODEL_MESSAGE)
        raise ModelPreflightError(_NO_PROVIDER_MESSAGE)


def admit_bound_model_route(model: object | None) -> None:
    """Refuse a doomed bound chat model before ``llm.call`` or fallback.

    Factory ``ChatOpenAI`` routes always carry a model id and need a
    usable provider. Scripted fakes used by planning tests have neither
    a model id nor an HTTP route, so they stay callable.
    """
    from langchain_openai import ChatOpenAI

    if model is None:
        require_callable_model_route(None, require_provider=False)
        return
    raw = (
        getattr(model, "model_name", None)
        or getattr(model, "model", None)
        or getattr(model, "name", None)
    )
    name = raw.strip() if isinstance(raw, str) else ""
    routed = isinstance(model, ChatOpenAI)
    if not name and not routed:
        return
    require_callable_model_route(name or None, require_provider=routed)


def preflight_model_configuration(
    *,
    environ: Mapping[str, str] | None = None,
    timeout: float = _DEFAULT_TIMEOUT_SECONDS,
    transport: httpx.BaseTransport | None = None,
    inventory_fn: Callable[[], object] | None = None,
) -> PreflightReport:
    """Diagnose the resolved model chain when explicitly called by doctor.

    Module-level agents must load without credentials, and normal graph
    execution does not call this function. Runtime admission needs a
    separate gate bound to the model route actually selected for a run.
    """
    env = os.environ if environ is None else environ
    inventory = _resolved_inventory(inventory_fn)
    chain: list[AuthMethod] = list(getattr(inventory, "resolved_chain", ()) or ())
    if not chain:
        if _custom_openai_missing_model(env):
            raise ModelPreflightError(_CUSTOM_OPENAI_MODEL_MESSAGE)
        raise ModelPreflightError(_NO_PROVIDER_MESSAGE)

    if env.get(SKIP_ENV, "").strip().lower() in {"1", "true", "yes", "on"}:
        log.info("%s set; skipping model preflight endpoint checks", SKIP_ENV)
        return PreflightReport(warnings=[f"{SKIP_ENV} set; endpoint checks skipped"])

    report = PreflightReport()
    for method in chain:
        spec = _LOCAL_PROVIDERS.get(method)
        if spec is None:
            continue
        label, base_env, model_env, default_base, default_model = spec
        base = env.get(base_env, "").strip()
        model = env.get(model_env, "").strip()
        if is_placeholder_value(base) and base:
            base = ""
        if is_placeholder_value(model) and model:
            model = ""
        base = base or default_base
        model = model or default_model
        # The primary provider is required; a later local fallback can warn.
        strict = chain[0] == method
        try:
            loaded = validate_local_model(
                method, base=base, model=model, timeout=timeout, transport=transport
            )
        except ModelPreflightError as exc:
            if strict:
                raise
            message = f"{label} fallback will likely fail: {exc}"
            log.warning(message)
            report.warnings.append(message)
            continue
        report.checked_methods.append(method)
        report.discovered_models[method.value] = loaded
    return report
