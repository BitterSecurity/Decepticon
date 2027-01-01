"""Create new private files for sensitive telemetry copies."""

import os
from typing import TextIO


def _owner_only(path: str, flags: int) -> int:
    return os.open(path, flags, 0o600)


def create_private_output(path: str) -> TextIO:
    # Exclusive creation also rejects existing links without a check/open race.
    return open(path, "x", encoding="utf-8", opener=_owner_only)
