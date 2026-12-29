from __future__ import annotations

import hashlib
from email.message import Message
from io import BytesIO
from pathlib import Path
from urllib.error import HTTPError

import pytest

from decepticon.skillogy.builder.stix_bootstrap import STIX_SHA256, STIX_URL, ensure_stix_bundle


class _Response(BytesIO):
    def __enter__(self) -> _Response:
        return self

    def __exit__(self, *_args: object) -> None:
        self.close()


class _InterruptedResponse(_Response):
    def read(self, size: int | None = -1) -> bytes:
        if self.tell() == 0:
            return super().read(size)
        raise TimeoutError("response body stalled")


def test_pinned_release_checksum_is_current() -> None:
    assert STIX_URL.startswith(
        "https://raw.githubusercontent.com/mitre-attack/attack-stix-data/6c3719993d0401de199203ecc3f369544d9e091c/"
    )
    assert STIX_SHA256 == "bdf1ce86a4e604214c5076d37ae4dcb322678afc528df8492e6fdc1b554f5da3"


def test_bootstrap_downloads_verifies_and_reuses_pinned_bundle(tmp_path: Path, monkeypatch) -> None:
    payload = b'{"type":"bundle"}'
    expected = hashlib.sha256(payload).hexdigest()
    calls: list[str] = []

    def opener(url: str, timeout: int) -> _Response:
        calls.append(url)
        assert timeout == 30
        return _Response(payload)

    monkeypatch.setattr("decepticon.skillogy.builder.stix_bootstrap.urlopen", opener)
    destination = tmp_path / "cache" / "enterprise.json"

    assert (
        ensure_stix_bundle(destination, url="https://example.test/stix", expected_sha256=expected)
        == destination
    )
    assert destination.read_bytes() == payload
    assert (
        ensure_stix_bundle(destination, url="https://example.test/stix", expected_sha256=expected)
        == destination
    )
    assert calls == ["https://example.test/stix"]


def test_bootstrap_rejects_corrupt_existing_bundle_without_network(
    tmp_path: Path, monkeypatch
) -> None:
    destination = tmp_path / "enterprise.json"
    destination.write_text("bad", encoding="utf-8")

    def opener(*_args: object, **_kwargs: object) -> _Response:
        raise AssertionError("network must not be used for a corrupt existing cache")

    monkeypatch.setattr("decepticon.skillogy.builder.stix_bootstrap.urlopen", opener)

    with pytest.raises(ValueError, match="SHA-256 mismatch"):
        ensure_stix_bundle(destination, expected_sha256="0" * 64)


def _http_error(code: int, reason: str) -> HTTPError:
    return HTTPError(
        "https://example.test/stix",
        code,
        reason,
        hdrs=Message(),
        fp=BytesIO(b""),
    )


def test_bootstrap_retries_transient_http_503_then_installs_verified_bundle(
    tmp_path: Path, monkeypatch
) -> None:
    payload = b'{"type":"bundle"}'
    expected = hashlib.sha256(payload).hexdigest()
    calls: list[str] = []
    sleeps: list[float] = []

    def opener(url: str, timeout: int) -> _Response:
        calls.append(url)
        assert timeout == 30
        if len(calls) == 1:
            raise _http_error(503, "Backend.max_conn reached")
        return _Response(payload)

    monkeypatch.setattr("decepticon.skillogy.builder.stix_bootstrap.urlopen", opener)
    monkeypatch.setattr("time.sleep", lambda seconds: sleeps.append(seconds))
    destination = tmp_path / "enterprise.json"

    assert (
        ensure_stix_bundle(destination, url="https://example.test/stix", expected_sha256=expected)
        == destination
    )
    assert destination.read_bytes() == payload
    assert calls == ["https://example.test/stix", "https://example.test/stix"]
    assert sleeps == [1.0]


def test_bootstrap_restarts_after_response_read_timeout(tmp_path: Path, monkeypatch) -> None:
    payload = b'{"type":"bundle"}'
    expected = hashlib.sha256(payload).hexdigest()
    calls: list[str] = []
    sleeps: list[float] = []

    def opener(url: str, timeout: int) -> _Response:
        calls.append(url)
        assert timeout == 30
        if len(calls) == 1:
            return _InterruptedResponse(b"partial")
        return _Response(payload)

    monkeypatch.setattr("decepticon.skillogy.builder.stix_bootstrap.urlopen", opener)
    monkeypatch.setattr("time.sleep", lambda seconds: sleeps.append(seconds))
    destination = tmp_path / "enterprise.json"

    assert (
        ensure_stix_bundle(destination, url="https://example.test/stix", expected_sha256=expected)
        == destination
    )
    assert destination.read_bytes() == payload
    assert calls == ["https://example.test/stix"] * 2
    assert sleeps == [1.0]
    assert list(tmp_path.glob(".enterprise.json.*")) == []


def test_bootstrap_does_not_retry_permanent_http_404(tmp_path: Path, monkeypatch) -> None:
    calls: list[str] = []

    def opener(url: str, timeout: int) -> _Response:
        calls.append(url)
        raise _http_error(404, "Not Found")

    monkeypatch.setattr("decepticon.skillogy.builder.stix_bootstrap.urlopen", opener)

    def fail_sleep(_seconds: float) -> None:
        raise AssertionError("404 must not sleep")

    monkeypatch.setattr("time.sleep", fail_sleep)
    destination = tmp_path / "enterprise.json"

    with pytest.raises(HTTPError, match="404"):
        ensure_stix_bundle(destination, url="https://example.test/stix", expected_sha256="0" * 64)
    assert calls == ["https://example.test/stix"]
    assert not destination.exists()
    assert list(tmp_path.glob(".enterprise.json.*")) == []


def test_bootstrap_gives_up_after_repeated_http_503(tmp_path: Path, monkeypatch) -> None:
    calls: list[str] = []
    sleeps: list[float] = []

    def opener(url: str, timeout: int) -> _Response:
        calls.append(url)
        raise _http_error(503, "Backend.max_conn reached")

    monkeypatch.setattr("decepticon.skillogy.builder.stix_bootstrap.urlopen", opener)
    monkeypatch.setattr("time.sleep", lambda seconds: sleeps.append(seconds))
    destination = tmp_path / "enterprise.json"

    with pytest.raises(HTTPError, match="503"):
        ensure_stix_bundle(destination, url="https://example.test/stix", expected_sha256="0" * 64)
    assert calls == ["https://example.test/stix"] * 4
    assert sleeps == [1.0, 2.0, 4.0]
    assert not destination.exists()
    assert list(tmp_path.glob(".enterprise.json.*")) == []
