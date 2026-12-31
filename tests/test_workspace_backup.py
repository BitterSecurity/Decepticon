"""Exercise the offline utility with disposable synthetic workspaces."""

import errno
import io
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "workspace_backup.py"
TIMESTAMP = 1_700_000_000_123_456_789


class WorkspaceBackupTests(unittest.TestCase):
    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.source = self.root / "source"
        self.backup = self.root / "backup"
        self.restored = self.root / "restored"
        self.source.mkdir(mode=0o700)
        (self.source / ".hidden").write_bytes(b"fixture\x00\xff")
        (self.source / "notes").mkdir()
        (self.source / "notes" / "empty").mkdir()
        tool = self.source / "notes" / "run me"
        tool.write_bytes(b"synthetic\n")
        tool.chmod(0o751)
        (self.source / "notes").chmod(0o550)
        for path in (tool, self.source / "notes", self.source):
            os.utime(path, ns=(TIMESTAMP, TIMESTAMP))

    def cli(self, *args: str | Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-B", SCRIPT, *args],
            cwd=self.root,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )

    def success(self, *args: str | Path) -> None:
        result = self.cli(*args)
        self.assertEqual(result.returncode, 0, result.stderr)

    def refused(self, *args: str | Path) -> str:
        result = self.cli(*args)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertTrue(result.stderr.strip())
        self.assertFalse(list(self.root.glob(".workspace-backup-*")))
        return result.stderr

    def test_reference_manifest_must_be_checked_before_comparing_trees(self):
        self.success("backup", self.source, "reference")
        self.success("backup", self.source, self.backup)
        reference = self.root / "reference"
        manifest = reference / "manifest.json"
        manifest.write_bytes(manifest.read_bytes() + b" ")
        # validate sees only the first operand's tree, never its parent manifest.
        self.success("validate", reference / "workspace", self.backup)
        self.refused("inspect", reference)

    def run_with_sync(
        self, action: str, source: Path, target: Path, inspect: Callable[[os.stat_result], None]
    ) -> tuple[object, str, str]:
        import fcntl

        from scripts import workspace_backup

        fsync, fcntl_call = os.fsync, fcntl.fcntl

        def observed_fsync(fd: int) -> None:
            inspect(os.fstat(fd))
            return fsync(fd)

        def observed_fcntl(fd: int, command: int, *args: int) -> int:
            if command == getattr(fcntl, "F_FULLFSYNC", None):
                inspect(os.fstat(fd))
            return fcntl_call(fd, command, *args)

        stdout, stderr = io.StringIO(), io.StringIO()
        with (
            patch.object(os, "fsync", observed_fsync),
            patch.object(fcntl, "fcntl", observed_fcntl),
            patch.object(sys, "argv", [str(SCRIPT), action, str(source), str(target)]),
            redirect_stdout(stdout),
            redirect_stderr(stderr),
        ):
            try:
                code = workspace_backup.main()
            except SystemExit as error:
                code = error.code
        return code, stdout.getvalue(), stderr.getvalue()

    def test_backup_flushes_tree_and_manifest_before_publish_and_parent_after(self) -> None:
        synced: dict[tuple[int, bool], list[tuple[int, int, int]]] = {}

        def observe(info: os.stat_result) -> None:
            synced.setdefault((info.st_ino, self.backup.exists()), []).append(
                (stat.S_IMODE(info.st_mode), info.st_mtime_ns, info.st_size)
            )

        code, _, stderr = self.run_with_sync("backup", self.source, self.backup, observe)
        self.assertEqual(code, 0, stderr)
        for path in (self.backup, *self.backup.rglob("*")):
            with self.subTest(path=path.relative_to(self.backup)):
                info = path.stat()
                self.assertIn(
                    (stat.S_IMODE(info.st_mode), info.st_mtime_ns, info.st_size),
                    synced.get((info.st_ino, False), []),
                )
        self.assertIn((self.root.stat().st_ino, True), synced)
        self.success("validate", self.source, self.backup)

    def test_file_sync_failure_leaves_destination_available_for_retry(self) -> None:
        def fail_file(info: os.stat_result) -> None:
            if stat.S_ISREG(info.st_mode):
                raise OSError(errno.EIO, "injected file sync failure")

        self.success("backup", self.source, self.backup)
        for action, source, target in (
            ("backup", self.source, self.root / "another-backup"),
            ("restore", self.backup, self.restored),
        ):
            with self.subTest(action=action):
                code, stdout, stderr = self.run_with_sync(action, source, target, fail_file)
                self.assertEqual(code, 1)
                self.assertEqual(stdout, "")
                self.assertIn("injected file sync failure", stderr)
                self.assertFalse(target.exists())
                self.assertFalse(list(self.root.glob(".workspace-backup-*")))
                self.success(action, source, target)

    def test_parent_sync_failure_reports_published_result_and_refuses_overwrite(self) -> None:
        parent_inode = self.root.stat().st_ino
        for action, source, target, workspace in (
            ("backup", self.source, self.backup, self.source),
            ("restore", self.backup, self.restored, self.restored),
        ):

            def fail_parent(info: os.stat_result, published_path: Path = target) -> None:
                if info.st_ino == parent_inode and published_path.exists():
                    raise OSError(errno.EIO, "injected parent sync failure")

            with self.subTest(action=action):
                code, stdout, stderr = self.run_with_sync(action, source, target, fail_parent)
                self.assertEqual(code, 1)
                self.assertEqual(stdout, "")
                self.assertIn("published", stderr)
                self.assertIn(str(target), stderr)
                self.assertIn("injected parent sync failure", stderr)
                self.success("validate", workspace, self.backup)
                existing_inode = target.stat().st_ino
                self.refused(action, source, target)
                self.assertEqual(target.stat().st_ino, existing_inode)

    def test_restore_read_only_root_preserves_mode_and_flushes_it(self) -> None:
        self.source.chmod(0o555)
        self.success("backup", self.source, self.backup)
        synced_modes: list[int] = []

        def observe(info: os.stat_result) -> None:
            if self.restored.exists() and info.st_ino == self.restored.stat().st_ino:
                synced_modes.append(stat.S_IMODE(info.st_mode))

        code, _, stderr = self.run_with_sync("restore", self.backup, self.restored, observe)
        self.assertEqual(code, 0, stderr)
        self.assertEqual(stat.S_IMODE(self.restored.stat().st_mode), 0o555)
        self.assertIn(0o555, synced_modes)
        self.success("validate", self.restored, self.backup)
        self.assertFalse(list(self.root.glob(".workspace-backup-*")))

    def test_backup_inspect_and_restore_without_the_original(self) -> None:
        self.success("backup", "source", "backup")
        self.success("validate", self.source, self.backup)
        self.source.rename(self.root / "offline")

        inspection = self.cli("inspect", "backup")
        self.assertEqual(inspection.returncode, 0, inspection.stderr)
        self.assertEqual(inspection.stderr, "")
        self.assertEqual(
            json.loads(inspection.stdout),
            {
                "status": "verified",
                "manifest_version": 1,
                "regular_files": 2,
                "directories": 3,
                "total_bytes": 19,
                "coverage": {
                    "included": [
                        "regular_files",
                        "directories",
                        "permission_bits",
                        "modification_times",
                    ],
                    "excluded": [
                        "session_checkpoints",
                        "database_snapshots",
                        "live_state",
                        "ownership",
                        "acls",
                        "extended_attributes",
                    ],
                },
            },
        )
        self.assertFalse(self.restored.exists())

        restore = self.cli("restore", self.backup, self.restored)
        self.assertEqual(restore.returncode, 0, restore.stderr)
        self.assertEqual(
            restore.stdout.splitlines()[0], f"restore complete: {str(self.restored)!r}"
        )
        for detail in (
            "regular files: 2",
            "19 bytes",
            "directories: 3",
            "Not restored:",
            "session checkpoints",
            "database snapshots",
            "live runtime state",
        ):
            self.assertIn(detail, restore.stdout)
        self.success("validate", self.restored, self.backup)
        self.assertEqual(
            {str(path.relative_to(self.restored)) for path in self.restored.rglob("*")},
            {".hidden", "notes", "notes/empty", "notes/run me"},
        )
        self.assertEqual((self.restored / ".hidden").read_bytes(), b"fixture\x00\xff")
        restored_file = self.restored / "notes" / "run me"
        self.assertEqual(restored_file.read_bytes(), b"synthetic\n")
        for path, mode in (
            (self.restored, 0o700),
            (self.restored / "notes", 0o550),
            (restored_file, 0o751),
        ):
            with self.subTest(path=path.name):
                self.assertEqual(stat.S_IMODE(path.stat().st_mode), mode)
                self.assertEqual(path.stat().st_mtime_ns, TIMESTAMP)

    def test_inspect_accepts_an_empty_version_one_bundle(self) -> None:
        self.backup.mkdir()
        workspace = self.backup / "workspace"
        workspace.mkdir()
        workspace.chmod(0o700)
        os.utime(workspace, ns=(TIMESTAMP, TIMESTAMP))
        (self.backup / "manifest.json").write_text(
            '{"entries": {".": {"kind": "directory", "mode": 448, '
            '"mtime_ns": 1700000000123456789}}, "version": 1}\n',
            encoding="utf-8",
        )

        result = self.cli("inspect", self.backup)
        self.assertEqual(result.returncode, 0, result.stderr)
        summary = json.loads(result.stdout)
        self.assertEqual(
            (summary["regular_files"], summary["directories"], summary["total_bytes"]), (0, 1, 0)
        )

    def test_validate_rejects_a_changed_original(self) -> None:
        self.success("backup", self.source, self.backup)
        path = self.source / ".hidden"
        original = path.stat()
        path.write_bytes(b"changed\x00\xff")
        os.utime(path, ns=(original.st_atime_ns, original.st_mtime_ns))
        self.refused("validate", self.source, self.backup)
        self.success("restore", self.backup, self.restored)
        self.assertEqual((self.restored / ".hidden").read_bytes(), b"fixture\x00\xff")

    def test_rejects_corrupted_backup_without_publishing_a_restore(self) -> None:
        self.success("backup", self.source, self.backup)
        path = self.backup / "workspace" / ".hidden"
        original = path.stat()
        path.write_bytes(b"changed\x00\xff")
        os.utime(path, ns=(original.st_atime_ns, original.st_mtime_ns))
        self.refused("inspect", self.backup)
        self.refused("validate", self.source, self.backup)
        self.refused("restore", self.backup, self.restored)
        self.assertFalse(self.restored.exists())
        self.assertEqual((self.source / ".hidden").read_bytes(), b"fixture\x00\xff")

    def test_inspect_rejects_a_file_not_in_the_manifest(self) -> None:
        self.success("backup", self.source, self.backup)
        workspace = self.backup / "workspace"
        before = workspace.stat()
        (workspace / "private-added-file").write_bytes(b"synthetic")
        os.utime(workspace, ns=(before.st_atime_ns, before.st_mtime_ns))

        stderr = self.refused("inspect", self.backup)
        self.assertNotIn("private-added-file", stderr)
        self.refused("restore", self.backup, self.restored)
        self.assertFalse(self.restored.exists())

    def test_rejects_a_tampered_manifest_and_can_retry_after_repair(self) -> None:
        self.success("backup", self.source, self.backup)
        manifest = self.backup / "manifest.json"
        original = manifest.read_bytes()
        manifest.write_bytes(b'{"path":"../source"}\n')
        self.refused("inspect", self.backup)
        self.refused("restore", self.backup, self.restored)
        self.assertFalse(self.restored.exists())
        manifest.write_bytes(original)
        self.success("restore", self.backup, self.restored)
        self.success("validate", self.restored, self.backup)

    def test_rejects_links_and_special_workspace_entries(self) -> None:
        dangling = self.source / "dangling"
        dangling.symlink_to(self.root / "missing")
        self.refused("backup", self.source, self.backup)
        dangling.unlink()
        fifo = self.source / "fifo"
        os.mkfifo(fifo)
        self.refused("backup", self.source, self.backup)
        fifo.unlink()
        linked = self.source / "linked"
        os.link(self.source / ".hidden", linked)
        self.refused("backup", self.source, self.backup)
        linked.unlink()
        self.assertFalse(self.backup.exists())
        self.success("backup", self.source, self.backup)
        path = self.backup / "workspace" / ".hidden"
        path.unlink()
        path.symlink_to(self.source / ".hidden")
        stderr = self.refused("inspect", self.backup)
        self.assertNotIn(".hidden", stderr)
        self.assertNotIn(str(self.backup), stderr)
        self.refused("restore", self.backup, self.restored)
        self.assertFalse(self.restored.exists())

    def test_rejects_symlink_ancestors_and_overlapping_or_unsafe_paths(self) -> None:
        alias = self.root / "alias"
        alias.symlink_to(self.source, target_is_directory=True)
        for source, destination in (
            (alias, self.backup),
            (alias / "notes", self.backup),
            (self.source, alias / "nested"),
            (self.source, self.source / "nested"),
            (self.source, self.source / ".." / "backup"),
            (self.source, self.root / "missing-parent" / "backup"),
        ):
            with self.subTest(source=source, destination=destination):
                self.refused("backup", source, destination)
        self.assertFalse(self.backup.exists())
        self.assertFalse((self.source / "nested").exists())
        self.success("backup", self.source, self.backup)
        self.refused("restore", self.backup, self.backup / "nested")
        self.assertFalse((self.backup / "nested").exists())

    def test_never_replaces_existing_empty_directories_files_or_dangling_links(self) -> None:
        existing = self.root / "existing"
        existing.mkdir()
        self.refused("backup", self.source, existing)
        self.assertEqual(list(existing.iterdir()), [])
        self.success("backup", self.source, self.backup)
        self.refused("restore", self.backup, self.source)
        self.refused("restore", self.backup, existing)
        self.assertEqual(list(existing.iterdir()), [])
        existing.rmdir()
        existing.write_bytes(b"keep me")
        self.refused("restore", self.backup, existing)
        self.assertEqual(existing.read_bytes(), b"keep me")
        existing.unlink()
        existing.symlink_to(self.root / "missing")
        self.refused("restore", self.backup, existing)
        self.assertTrue(existing.is_symlink())
        self.assertFalse((self.root / "missing").exists())

    def test_concurrent_backups_publish_one_complete_result(self) -> None:
        with ThreadPoolExecutor(max_workers=2) as pool:
            first = pool.submit(self.cli, "backup", self.source, self.backup)
            second = pool.submit(self.cli, "backup", self.source, self.backup)
            self.assertEqual(
                sorted((first.result().returncode, second.result().returncode)), [0, 1]
            )
        self.success("validate", self.source, self.backup)
        self.assertFalse(list(self.root.glob(".workspace-backup-*")))

    def test_publish_refuses_an_empty_directory_created_after_preflight(self) -> None:
        from scripts.workspace_backup import publish

        stage = self.root / "stage"
        stage.mkdir()
        (stage / "result").mkdir()
        self.restored.mkdir()
        existing_inode = self.restored.stat().st_ino
        stage_fd = os.open(stage, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, stage_fd)
        parent_fd = os.open(self.root, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, parent_fd)
        with self.assertRaises(FileExistsError):
            publish(stage_fd, parent_fd, self.restored.name)
        self.assertEqual(self.restored.stat().st_ino, existing_inode)
        self.assertTrue((stage / "result").is_dir())
