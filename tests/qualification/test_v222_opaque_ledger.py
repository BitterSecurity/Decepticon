"""Opaque seven-file v2 checkpoint archive and export boundaries."""

import importlib.util
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest
import unittest.mock as mock

SCRIPT = pathlib.Path(__file__).resolve().parents[2] / "scripts/qualification/v222_opaque_ledger.py"
SPEC = importlib.util.spec_from_file_location("v222_opaque_ledger", SCRIPT)
assert SPEC and SPEC.loader
ledger = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ledger)


class LedgerPlatformTest(unittest.TestCase):
    def test_unsupported_host_refuses_before_opening_files(self) -> None:
        path = pathlib.Path("/fixture")
        with mock.patch.object(sys, "platform", "darwin"), mock.patch.object(os, "open") as opened:
            for operation, args in (
                (ledger.archive, (path, path)),
                (ledger.verify, (path,)),
                (ledger.export, (path, path)),
            ):
                with self.subTest(operation=operation.__name__):
                    with self.assertRaisesRegex(ledger.LedgerError, "require Linux"):
                        operation(*args)
            opened.assert_not_called()


@unittest.skipUnless(sys.platform == "linux", "requires Linux O_PATH, procfs and renameat2")
class OpaqueLedgerTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="v222-ledger-test-")
        self.addCleanup(self.tmp.cleanup)
        self.root = pathlib.Path(self.tmp.name).resolve()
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
        with self.assertRaises(ledger.LedgerError):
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

    def test_fifo_refuses_without_blocking_or_publishing(self) -> None:
        name = ledger.FILES[0]
        (self.source / name).unlink()
        os.mkfifo(self.source / name)
        archive = self.root / "archive"
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "archive", str(self.source), str(archive)],
            capture_output=True,
            text=True,
            timeout=2,
            check=False,
        )
        self.assertEqual(result.returncode, 1)
        self.assertFalse(archive.exists())

        (self.source / name).unlink()
        (self.source / name).write_bytes(b"ordinary")
        ledger.archive(self.source, archive)
        (archive / "files" / name).unlink()
        os.mkfifo(archive / "files" / name)
        for action in ("verify", "export"):
            args = [sys.executable, str(SCRIPT), action, str(archive)]
            if action == "export":
                args.append(str(self.root / "exported"))
            result = subprocess.run(args, capture_output=True, text=True, timeout=2, check=False)
            self.assertEqual(result.returncode, 1)
        self.assertFalse((self.root / "exported").exists())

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

    def test_archived_file_mode_tamper_refuses(self) -> None:
        archive = self.root / "archive"
        ledger.archive(self.source, archive)
        (archive / "files" / ledger.FILES[0]).chmod(0o644)
        with self.assertRaises(ledger.LedgerError):
            ledger.verify(archive)
        with self.assertRaises(ledger.LedgerError):
            ledger.export(archive, self.root / "exported")
        self.assertFalse((self.root / "exported").exists())

    def test_ledger_directory_and_metadata_mode_tamper_refuses(self) -> None:
        for changed in ("archive", "files", "manifest.json", "receipt.sha256"):
            target = self.root / f"archive-{changed}"
            ledger.archive(self.source, target)
            path = target if changed == "archive" else target / changed
            path.chmod(0o755 if path.is_dir() else 0o644)
            with self.assertRaises(ledger.LedgerError):
                ledger.verify(target)

    def test_cleanup_uses_parent_fd_after_parent_rename(self) -> None:
        parent = self.root / "output-parent"
        renamed = self.root / "renamed-parent"
        parent.mkdir()

        def move_parent_then_fail(*_args: object, **_kwargs: object) -> None:
            parent.rename(renamed)
            raise ledger.LedgerError("injected copy failure")

        with mock.patch.object(ledger, "copy_file", side_effect=move_parent_then_fail):
            with self.assertRaises(ledger.LedgerError):
                ledger.archive(self.source, parent / "archive")
        self.assertEqual(list(renamed.iterdir()), [])

    def test_published_sync_failure_reports_existing_destination(self) -> None:
        target = self.root / "archive"

        def rename_then_fail(parent_fd: int, stage: str, destination: str) -> None:
            os.rename(stage, destination, src_dir_fd=parent_fd, dst_dir_fd=parent_fd)
            raise ledger.PublishedError("destination was published, but parent sync failed")

        with mock.patch.object(ledger, "publish", side_effect=rename_then_fail):
            with self.assertRaisesRegex(ledger.PublishedError, "published"):
                ledger.archive(self.source, target)
        self.assertTrue(target.is_dir())
        self.assertEqual(ledger.verify(target)[0]["name"], ledger.FILES[0])

    def test_postpublish_readback_failure_reports_existing_destination(self) -> None:
        target = self.root / "archive"
        original = ledger.archive_files
        calls = 0

        def fail_second_readback(fd: int) -> list[dict[str, object]]:
            nonlocal calls
            calls += 1
            if calls == 2:
                raise ledger.LedgerError("injected readback failure")
            return original(fd)

        with mock.patch.object(ledger, "archive_files", side_effect=fail_second_readback):
            with self.assertRaisesRegex(ledger.PublishedError, "readback failed"):
                ledger.archive(self.source, target)
        self.assertTrue(target.is_dir())
        self.assertEqual(ledger.verify(target)[0]["name"], ledger.FILES[0])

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
