from __future__ import annotations

import pytest

from decepticon_sandbox.server.app import _read_bounded_evidence


def test_bounded_evidence_read_rejects_symlinks_and_escape(tmp_path):
    root = tmp_path / "workspace"
    folder = root / "findings" / "evidence"
    folder.mkdir(parents=True)
    (folder / "proof.txt").write_bytes(b"proof")
    assert _read_bounded_evidence("findings/evidence/proof.txt", str(root)) == b"proof"
    (folder / "link.txt").symlink_to(folder / "proof.txt")
    with pytest.raises(OSError):
        _read_bounded_evidence("findings/evidence/link.txt", str(root))
    with pytest.raises(ValueError):
        _read_bounded_evidence("findings/evidence/../proof.txt", str(root))
    (folder / "large.bin").write_bytes(b"x" * (1024 * 1024 + 1))
    with pytest.raises(ValueError):
        _read_bounded_evidence("findings/evidence/large.bin", str(root))
