"""Custom OpenAI endpoint rules shared with the standalone LiteLLM image.

Keep this module stdlib-only. The image copies it without the rest of the package.
"""

from __future__ import annotations

import os
from collections.abc import Mapping

CUSTOM_OPENAI_PREFIX = "custom/"
CUSTOM_OPENAI_DEFAULT_MODEL = "gpt-4o-mini"
CUSTOM_OPENAI_BASE_ENV = "CUSTOM_OPENAI_API_BASE"
CUSTOM_OPENAI_KEY_ENV = "CUSTOM_OPENAI_API_KEY"
CUSTOM_OPENAI_MODEL_ENV = "CUSTOM_OPENAI_MODEL"

_PLACEHOLDER_TOKENS: tuple[str, ...] = (
    "placeholder",
    "not-used",
    "not_used",
    "dummy",
    "fake",
    "example",
    "changeme",
    "replace-me",
    "replace_me",
)

_PLACEHOLDER_LITERALS: frozenset[str] = frozenset({"", "none", "null", "-", "n/a", "na", "todo"})


def is_placeholder_value(value: str | None, *, whole_value_markers: bool = False) -> bool:
    """Return True when ``value`` is unset or an obvious placeholder.

    Shared across all providers (re-exported by ``decepticon_core.types.llm``
    and mirrored in Go/TS/Rust). Stock ``.env`` templates ship placeholder
    values next to default URLs (e.g. LM Studio base + placeholder model),
    so every provider rejects explicit placeholders rather than treating
    non-empty text as configured.
    """
    if value is None:
        return True
    text = value.strip()
    lower = text.lower()
    if lower in _PLACEHOLDER_LITERALS:
        return True
    if lower.startswith("your-") or lower.endswith("-here"):
        return True
    if whole_value_markers:
        # Existing generic LiteLLM routes only recognize markers wrapping the entire field.
        if text.startswith("__") and text.endswith("__") and len(text) > 4:
            return True
        if text.startswith("<") and text.endswith(">"):
            return True
    else:
        for opening, closing in (("__", "__"), ("<", ">")):
            start = lower.find(opening)
            if start >= 0 and lower.find(closing, start + len(opening)) > start + len(opening):
                return True
    return any(token in lower for token in _PLACEHOLDER_TOKENS)


def strip_custom_openai_prefix(model: str) -> str:
    slug = model.strip()
    while slug.lower().startswith(CUSTOM_OPENAI_PREFIX):
        slug = slug[len(CUSTOM_OPENAI_PREFIX) :].strip()
    return slug


def qualify_custom_openai_model(model: str) -> str | None:
    """Return a single canonical prefix, never a qualified template value."""
    slug = strip_custom_openai_prefix(model)
    if is_placeholder_value(model) or is_placeholder_value(slug):
        return None
    return f"{CUSTOM_OPENAI_PREFIX}{slug}"


def is_custom_openai_configured(env: Mapping[str, str] | None = None) -> bool:
    """A custom server defines its own key format, including the length."""
    source = env if env is not None else os.environ
    if is_placeholder_value(source.get(CUSTOM_OPENAI_BASE_ENV)) or is_placeholder_value(
        source.get(CUSTOM_OPENAI_KEY_ENV)
    ):
        return False
    raw = source.get(CUSTOM_OPENAI_MODEL_ENV, "").strip()
    return not raw or qualify_custom_openai_model(raw) is not None


def resolve_custom_openai_route(env: Mapping[str, str] | None = None) -> str | None:
    """Only advertise a proxy route when both base and key are configured."""
    source = env if env is not None else os.environ
    if not is_custom_openai_configured(source):
        return None
    raw = source.get(CUSTOM_OPENAI_MODEL_ENV, "").strip()
    return qualify_custom_openai_model(raw or CUSTOM_OPENAI_DEFAULT_MODEL)


def resolve_custom_openai_model(env: Mapping[str, str] | None = None) -> str | None:
    """Resolve for an already selected credential, even with just a base or model."""
    source = env if env is not None else os.environ
    base = source.get(CUSTOM_OPENAI_BASE_ENV, "").strip()
    key = source.get(CUSTOM_OPENAI_KEY_ENV, "").strip()
    raw = source.get(CUSTOM_OPENAI_MODEL_ENV, "").strip()
    if not (base or raw):
        return None
    if (base and is_placeholder_value(base)) or (key and is_placeholder_value(key)):
        return None
    return qualify_custom_openai_model(raw or CUSTOM_OPENAI_DEFAULT_MODEL)
