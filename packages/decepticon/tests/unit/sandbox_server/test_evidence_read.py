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


def test_browser_frame_read_has_separate_bound_and_no_follow(tmp_path):
    root = tmp_path / "workspace"
    folder = root / "evidence" / "browser"
    folder.mkdir(parents=True)
    (folder / "frame.png").write_bytes(b"p" * (1024 * 1024 + 1))
    assert len(_read_bounded_evidence("evidence/browser/frame.png", str(root),
                                      allowed_roots=("evidence/browser/",), limit=4 * 1024 * 1024)) == 1024 * 1024 + 1
    (folder / "link.png").symlink_to(folder / "frame.png")
    with pytest.raises(OSError):
        _read_bounded_evidence("evidence/browser/link.png", str(root),
                               allowed_roots=("evidence/browser/",), limit=4 * 1024 * 1024)
    with pytest.raises(ValueError):
        _read_bounded_evidence("findings/evidence/large.bin", str(root),
                               allowed_roots=("evidence/browser/",), limit=4 * 1024 * 1024)
