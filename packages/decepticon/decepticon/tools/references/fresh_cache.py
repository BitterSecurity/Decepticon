"""Memoize a reference read only while its cache epoch stays current."""

from __future__ import annotations

import threading
from collections.abc import Callable
from typing import Generic, TypeVar

Key = TypeVar("Key")
Value = TypeVar("Value")
Stamp = TypeVar("Stamp")

LOAD_ATTEMPTS = 8


class FreshCache(Generic[Key, Value, Stamp]):
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._epoch = 0
        self._entries: dict[Key, tuple[Stamp, Value]] = {}

    def load(
        self,
        key: Key,
        stamp: Callable[[], Stamp],
        read: Callable[[], Value],
    ) -> Value:
        latest: Value | None = None
        for _ in range(LOAD_ATTEMPTS):
            current = stamp()
            with self._lock:
                cached = self._entries.get(key)
                if cached is not None and cached[0] == current:
                    return cached[1]
                epoch = self._epoch
            value = read()
            latest = value
            after = stamp()
            with self._lock:
                if self._epoch != epoch or after != current:
                    continue
                self._entries[key] = (current, value)
                return value
        if latest is None:
            raise RuntimeError("reference cache load produced no value")
        return latest

    def begin(self, key: Key, stamp: Stamp) -> tuple[int, Value | None]:
        with self._lock:
            cached = self._entries.get(key)
            if cached is not None and cached[0] == stamp:
                return self._epoch, cached[1]
            return self._epoch, None

    def publish(
        self,
        key: Key,
        epoch: int,
        stamp: Stamp,
        value: Value,
        persist: Callable[[], Stamp] | None = None,
    ) -> Stamp | None:
        with self._lock:
            if self._epoch != epoch:
                return None
            stored = persist() if persist is not None else stamp
            self._entries[key] = (stored, value)
            return stored

    def invalidate(self) -> None:
        with self._lock:
            self._epoch += 1
            self._entries.clear()
