"""Canonical validation shared by operator clients without granting execution."""

import json
from typing import Final

from pydantic import ValidationError

from decepticon_core.types.engagement import RoE
from decepticon_core.types.roe import MachineEnforcement

MAX_ROE_BYTES: Final = 1_048_576


class OperatorRoEError(ValueError):
    """A reviewed document cannot be used as an operator scope declaration."""


def validate_operator_roe(payload: bytes) -> RoE:
    """Validate the original bytes; callers preserve extensions and byte identity."""
    if len(payload) > MAX_ROE_BYTES:
        raise OperatorRoEError("RoE exceeds the 1 MiB document limit.")
    try:
        document = json.loads(payload)
    except ValueError as exc:
        raise OperatorRoEError("Invalid RoE: malformed JSON document.") from exc
    try:
        roe = RoE.model_validate(document)
    except ValidationError as exc:
        details = "; ".join(
            f"{'.'.join(map(str, error['loc'])) or 'document'}: {error['msg']}"
            for error in exc.errors(include_input=False, include_context=False, include_url=False)
        )
        raise OperatorRoEError(f"Invalid RoE: {details}") from exc
    try:
        MachineEnforcement.from_document(document)
    except (TypeError, ValueError) as exc:
        raise OperatorRoEError(f"Invalid RoE: {exc}") from exc
    if not roe.engagement_name.strip() or not roe.authorization_reference.strip():
        raise OperatorRoEError(
            "RoE requires a non-empty engagement_name and authorization_reference."
        )
    if not roe.in_scope or any(not entry.target.strip() for entry in roe.in_scope):
        raise OperatorRoEError("RoE requires at least one non-empty in_scope target.")
    return roe
