"""Versioned host-source and proxy-refresh credential reconciliation.

The host CLI remains authoritative for its own file. LiteLLM only writes an
overlay tied to the digest of the latest host publication. Both mounts are
directories so atomic replacements stay visible across Docker bind mounts.
"""

from __future__ import annotations

import copy
import fcntl
import os
import stat
import time
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Callable, Iterator

import litellm
from oauth_token_store import read_json_file, write_json_atomic


class CredentialMirror:
    def __init__(
        self,
        provider: str,
        source_dir: Path,
        overlay_dir: Path,
        normalize: Callable[[dict[str, Any]], dict[str, Any] | None],
    ) -> None:
        self.provider = provider
        self.source = source_dir / "current.json"
        self.overlay = overlay_dir / "current.json"
        self.pending = overlay_dir / "pending.json"
        self.lock = overlay_dir / ".refresh.lock"
        self.normalize = normalize

    def _error(self, detail: str) -> litellm.AuthenticationError:
        return litellm.AuthenticationError(
            message=f"{self.provider} credential mirror: {detail}. Run 'decepticon start' or re-login.",
            model="auth",
            llm_provider="auth",
        )

    def _source(self) -> tuple[str, dict[str, Any]]:
        try:
            if not stat.S_ISREG(self.source.lstat().st_mode):
                raise self._error("source state is not a regular file")
        except FileNotFoundError:
            raise self._error("source state is unavailable") from None
        except OSError:
            raise self._error("source state is inaccessible") from None
        envelope = read_json_file(self.source)
        if envelope is None or envelope.get("version") != 1:
            raise self._error("source state is unavailable")
        checked = envelope.get("checked_at")
        if not isinstance(checked, str):
            raise self._error("source heartbeat is invalid")
        from datetime import datetime

        try:
            stamp = datetime.fromisoformat(checked.replace("Z", "+00:00")).timestamp()
        except ValueError:
            raise self._error("source heartbeat is invalid") from None
        if abs(time.time() - stamp) > 30:
            raise self._error("source heartbeat is stale")
        if envelope.get("missing") is True:
            raise self._error("selected host credential is missing")
        raw = envelope.get("payload")
        digest = envelope.get("digest")
        if not isinstance(raw, dict) or not isinstance(digest, str):
            raise self._error("source state is malformed")
        if len(digest) != 64 or any(ch not in "0123456789abcdef" for ch in digest):
            raise self._error("source digest is malformed")
        normalized = self.normalize(copy.deepcopy(raw))
        if normalized is None:
            raise self._error("selected host credential is invalid")
        return digest, normalized

    def _effective(self, *, own_pending: bool = False) -> tuple[str, int, dict[str, Any]]:
        digest, source = self._source()
        try:
            pending_exists = self.pending.lstat()
        except FileNotFoundError:
            pending_exists = None
        except OSError:
            raise self._error("refresh transaction is inaccessible") from None
        if pending_exists is not None:
            if not stat.S_ISREG(pending_exists.st_mode):
                raise self._error("refresh transaction is not a regular file")
            pending = read_json_file(self.pending)
            if pending is None or pending.get("version") != 1:
                raise self._error("refresh transaction is malformed")
            if pending.get("source_digest") == digest and not own_pending:
                raise self._error("previous refresh has an uncertain result")
        try:
            if not stat.S_ISREG(self.overlay.lstat().st_mode):
                raise self._error("refresh overlay is not a regular file")
            overlay_exists = True
        except FileNotFoundError:
            overlay_exists = False
        except OSError:
            raise self._error("refresh overlay is inaccessible") from None
        overlay = read_json_file(self.overlay)
        if overlay is None:
            if overlay_exists:
                raise self._error("refresh overlay is malformed")
            return digest, 0, source
        if overlay.get("version") != 1:
            raise self._error("refresh overlay has an unsupported version")
        if overlay.get("source_digest") != digest:
            return digest, 0, source
        revision = overlay.get("revision")
        payload = overlay.get("payload")
        if not isinstance(revision, int) or revision < 1 or not isinstance(payload, dict):
            raise self._error("refresh overlay is malformed")
        normalized = self.normalize(copy.deepcopy(payload))
        if normalized is None:
            raise self._error("refresh overlay is invalid")
        return digest, revision, normalized

    def get(self) -> dict[str, Any]:
        return self._effective()[2]

    @contextmanager
    def _locked(self) -> Iterator[None]:
        fd = -1
        try:
            fd = os.open(self.lock, os.O_CREAT | os.O_RDWR, 0o600)
            fcntl.flock(fd, fcntl.LOCK_EX)
        except OSError:
            if fd >= 0:
                os.close(fd)
            raise self._error("refresh lock is unavailable") from None
        try:
            yield
        finally:
            fcntl.flock(fd, fcntl.LOCK_UN)
            os.close(fd)

    def refresh(
        self,
        observed: dict[str, Any],
        provider_refresh: Callable[[dict[str, Any]], dict[str, Any]],
    ) -> dict[str, Any]:
        with self._locked():
            digest, revision, current = self._effective()
            if current != observed:
                return current
            transaction = {
                "version": 1,
                "source_digest": digest,
                "revision": revision + 1,
            }
            # Commit the pending state before calling a provider that may
            # rotate its refresh token. If the later overlay sync fails, a
            # restarted worker must not fall back to an invalid old token.
            if not write_json_atomic(self.pending, transaction):
                raise self._error("refresh transaction could not be prepared")
            refreshed = provider_refresh(copy.deepcopy(current))
            after_digest, after_revision, winner = self._effective(own_pending=True)
            if after_digest != digest or after_revision != revision:
                return winner
            state = {
                "version": 1,
                "source_digest": digest,
                "revision": revision + 1,
                "payload": refreshed,
            }
            if not write_json_atomic(self.overlay, state):
                raise self._error("refreshed token could not be persisted")
            try:
                self.pending.unlink()
            except OSError:
                raise self._error("refresh transaction could not be completed") from None
            # An external host login may have arrived during the rename.
            # Re-read and let its changed source generation take precedence.
            return self._effective()[2]
