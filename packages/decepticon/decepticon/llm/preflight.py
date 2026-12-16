"""Model configuration preflight — fail before the first LLM call.

Telemetry showed ~36% of installs never received a first LLM response,
with the LM Studio placeholder model as the largest single group: an
unconfigured install resolved to a placeholder model and only failed
when the first request hit the provider. Placeholder exclusion in
``decepticon_core.types.llm`` / ``factory`` now keeps such values out
of the chain entirely; this module adds the execution-time half:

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
"""

from __future__ import annotations

import os
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field

import httpx

from decepticon_core.types.llm import AuthMethod, is_placeholder_value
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
    """Raised when no callable model is configured, before any LLM call."""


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


def preflight_model_configuration(
    *,
    environ: Mapping[str, str] | None = None,
    timeout: float = _DEFAULT_TIMEOUT_SECONDS,
    transport: httpx.BaseTransport | None = None,
    inventory_fn: Callable[[], object] | None = None,
) -> PreflightReport:
    """Validate the resolved model chain before an engagement starts.

    Import-time construction stays permissive (module-level agents must
    load without credentials); this is the execution gate. Call it at
    engagement/CLI start, or via ``decepticon-cli auth doctor``.
    """
    env = os.environ if environ is None else environ
    if env.get(SKIP_ENV, "").strip().lower() in {"1", "true", "yes", "on"}:
        log.info("%s set; skipping model preflight endpoint checks", SKIP_ENV)
        return PreflightReport(warnings=[f"{SKIP_ENV} set; endpoint checks skipped"])

    if inventory_fn is None:
        from decepticon.llm.factory import auth_inventory

        inventory_fn = auth_inventory
    inventory = inventory_fn()
    chain: list[AuthMethod] = list(getattr(inventory, "resolved_chain", ()) or ())
    if not chain:
        raise ModelPreflightError(
            "No usable model provider is configured. Run `decepticon onboard` "
            "to select a provider (API key, subscription, or a local model "
            "server), or set a non-placeholder credential in ~/.decepticon/.env. "
            "Placeholder values from the stock template do not count as configured."
        )

    priority_explicit = bool(getattr(inventory, "priority_explicit", False))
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
        # Explicitly prioritized or sole local provider: fail fast.
        # Fallback-only entry behind a healthy primary: warn only.
        strict = priority_explicit or len(chain) == 1 or chain[0] == method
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
