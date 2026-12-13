import io
import json
import runpy
from pathlib import Path
from types import SimpleNamespace

import pytest

session_client = SimpleNamespace(
    **runpy.run_path(
        str(
            Path(__file__).parents[3]
            / "decepticon_sandbox/server/session_client.py"
        )
    )
)


class Response(io.BytesIO):
    code = 200


def test_download_bridge_accepts_a_response_above_the_general_limit(monkeypatch):
    encoded = "A" * session_client.MAX_MESSAGE_BYTES
    payload = json.dumps(
        {"files": [{"path": "/workspace/scan.json", "data_b64": encoded}]}
    ).encode()
    assert (
        session_client.MAX_MESSAGE_BYTES
        < len(payload)
        < session_client.MAX_DOWNLOAD_RESPONSE_BYTES
    )

    class Opener:
        def open(self, request, timeout):
            return Response(payload)

    monkeypatch.setattr(session_client.urllib.request, "build_opener", lambda *_: Opener())
    result = session_client.exchange({"path": "/download_files", "body": {"paths": []}})
    assert result["body"]["files"][0]["data_b64"] == encoded
    with pytest.raises(ValueError, match="session response too large"):
        session_client.exchange({"path": "/execute", "body": {}})


def test_download_limit_covers_one_maximum_kg_artifact():
    encoded_artifact = 4 * ((16 * 1024 * 1024 + 2) // 3)
    assert session_client.MAX_DOWNLOAD_RESPONSE_BYTES >= encoded_artifact + 64 * 1024
