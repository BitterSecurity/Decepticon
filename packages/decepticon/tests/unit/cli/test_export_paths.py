"""Filesystem errors should stay within the local export CLI boundary."""

from pathlib import Path

import pytest

from decepticon.cli import export_transcript, zip


@pytest.mark.parametrize("command", ["zip", "export-transcript"])
@pytest.mark.parametrize("conflict", ["directory", "file-parent"])
def test_export_path_error(command: str, conflict: str, tmp_path: Path, capsys) -> None:
    source = tmp_path / "engagements" / "demo"
    source.mkdir(parents=True)
    log = source / "events.jsonl"
    record = '{"ts":1,"type":"engagement_start","payload":{"name":"private note"}}\n'
    log.write_text(record, encoding="utf-8")
    existing = tmp_path / "existing"
    if conflict == "directory":
        existing.mkdir()
        output = existing
    else:
        existing.write_bytes(b"keep")
        output = existing / "export"

    args = ["demo", "--workspace", str(tmp_path), "--output", str(output)]
    status = zip.main(["export", *args]) if command == "zip" else export_transcript.main(args)
    captured = capsys.readouterr()
    assert status == 1
    assert captured.out == ""
    assert captured.err.startswith("error: ")
    assert len(captured.err.splitlines()) == 1
    assert "private note" not in captured.err
    assert log.read_text(encoding="utf-8") == record
    if conflict == "directory":
        assert not list(existing.iterdir())
    else:
        assert existing.read_bytes() == b"keep"
