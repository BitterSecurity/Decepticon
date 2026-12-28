"""Opaque seven-file v2 checkpoint archive and export boundaries."""

import importlib.util
import os
import pathlib
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).resolve().parents[2] / "scripts/qualification/v222_opaque_ledger.py"
SPEC = importlib.util.spec_from_file_location("v222_opaque_ledger", SCRIPT)
assert SPEC and SPEC.loader
ledger = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ledger)


class OpaqueLedgerTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="v222-ledger-test-")
        self.addCleanup(self.tmp.cleanup)
        self.root = pathlib.Path(self.tmp.name)
        self.source = self.root / "source"
        self.source.mkdir()
        for index, name in enumerate(ledger.FILES):
            (self.source / name).write_bytes(bytes([index, 0x80, 2, 0x2E]) * (index + 1))

    def test_archive_verify_export_preserves_all_bytes_and_modes(self) -> None:
        (self.source / ledger.FILES[0]).chmod(0o640)
        archive = self.root / "archive"
        exported = self.root / "exported"
        ledger.archive(self.source, archive)
        records = ledger.verify(archive)
        ledger.export(archive, exported)
        self.assertEqual([row["name"] for row in records], list(ledger.FILES))
        self.assertEqual(set(os.listdir(exported)), set(ledger.FILES))
        for name in ledger.FILES:
            self.assertEqual((self.source / name).read_bytes(), (exported / name).read_bytes())
        self.assertEqual((exported / ledger.FILES[0]).stat().st_mode & 0o777, 0o640)

    def test_unknown_or_missing_source_refuses_without_archive(self) -> None:
        (self.source / "unknown.pckl").write_bytes(b"extra")
        target = self.root / "archive"
        with self.assertRaises(ledger.LedgerError):
            ledger.archive(self.source, target)
        self.assertFalse(target.exists())
        (self.source / "unknown.pckl").unlink()
        (self.source / ledger.FILES[0]).unlink()
        with self.assertRaises(ledger.LedgerError):
            ledger.archive(self.source, target)
        self.assertFalse(target.exists())

    def test_source_symlinks_and_parent_traversal_refuse(self) -> None:
        name = ledger.FILES[0]
        (self.source / name).unlink()
        (self.source / name).symlink_to(self.source / ledger.FILES[1])
        with self.assertRaises(OSError):
            ledger.archive(self.source, self.root / "archive")
        alias = self.root / "alias"
        alias.symlink_to(self.source, target_is_directory=True)
        with self.assertRaises(OSError):
            ledger.archive(alias, self.root / "archive")
        with self.assertRaises(ledger.LedgerError):
            ledger.archive(self.root / ".." / "source", self.root / "archive")

    def test_target_parent_symlink_and_source_hardlink_refuse(self) -> None:
        alias = self.root / "alias"
        alias.symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(OSError):
            ledger.archive(self.source, alias / "archive")
        os.link(self.source / ledger.FILES[0], self.root / "linked-copy")
        with self.assertRaises(ledger.LedgerError):
            ledger.archive(self.source, self.root / "archive")
        self.assertFalse((self.root / "archive").exists())

    def test_corruption_and_destination_collision_refuse(self) -> None:
        archive = self.root / "archive"
        ledger.archive(self.source, archive)
        with self.assertRaises(OSError):
            ledger.archive(self.source, archive)
        name = ledger.FILES[-1]
        (archive / "files" / name).write_bytes(b"changed")
        with self.assertRaises(ledger.LedgerError):
            ledger.verify(archive)
        with self.assertRaises(ledger.LedgerError):
            ledger.export(archive, self.root / "exported")
        self.assertFalse((self.root / "exported").exists())

    def test_export_never_replaces_existing_destination(self) -> None:
        archive = self.root / "archive"
        ledger.archive(self.source, archive)
        destination = self.root / "exported"
        destination.mkdir()
        (destination / "keep").write_text("original")
        with self.assertRaises(OSError):
            ledger.export(archive, destination)
        self.assertEqual((destination / "keep").read_text(), "original")

    def test_manifest_path_injection_refuses(self) -> None:
        archive = self.root / "archive"
        ledger.archive(self.source, archive)
        manifest = archive / "manifest.json"
        manifest.write_bytes(
            manifest.read_bytes().replace(ledger.FILES[0].encode(), b"../outside.pckl")
        )
        (archive / "receipt.sha256").write_text(ledger.sha(manifest.read_bytes()) + "\n")
        with self.assertRaises(ledger.LedgerError):
            ledger.verify(archive)


if __name__ == "__main__":
    unittest.main()
