"""Create new private files for sensitive telemetry copies."""

import os
from collections.abc import Iterator
from contextlib import contextmanager
from typing import TextIO


def _owner_only(path: str, flags: int) -> int:
    return os.open(path, flags, 0o600)


@contextmanager
def create_private_output(path: str) -> Iterator[TextIO]:
    # Exclusive creation also rejects existing links without a check/open race.
    with open(path, "x", encoding="utf-8", opener=_owner_only) as stream:
        yield stream
