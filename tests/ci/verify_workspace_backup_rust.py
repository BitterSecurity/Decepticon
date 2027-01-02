"""Check V1 compatibility after scripts/dev-rust.sh build --locked --bin workspace_backup."""

import json
import os
import signal
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PYTHON = (sys.executable, "-B", ROOT / "scripts/workspace_backup.py")
STAMP = 1_700_000_000_123_456_789


def backup_binary(target: str) -> Path:
    return (ROOT / "runtime/quantum-agent" / target / "debug/workspace_backup").resolve()


class RustBackupTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        target = (
            os.environ.get("CARGO_TARGET_DIR")
            or subprocess.check_output(
                ["scripts/dev-rust.sh", "--print-target-dir"], cwd=ROOT, text=True
            ).strip()
        )
        binary = backup_binary(target)
        if not binary.is_file():
            raise FileNotFoundError(
                "Build workspace_backup with scripts/dev-rust.sh before running this check"
            )
        cls.rust = (binary,)

    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory(dir=ROOT)
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.source = self.root / "source"
        self.source.mkdir()
        self.addCleanup(self.source.chmod, 0o700)
        self.result = self.root / "result"

    def cli(self, command, *args, status=0):
        result = subprocess.run(
            [*command, *args],
            cwd=self.root,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        self.assertEqual(result.returncode, status, result.stderr)
        if status:
            self.assertTrue(result.stderr)
        return result

    def no_stage(self):
        self.assertEqual(list(self.root.glob(".workspace-backup-*")), [])

    def test_relative_target_finds_the_same_binary_as_an_absolute_path(self) -> None:
        target = self.root / "build"
        target.mkdir()
        (target / "debug").symlink_to(self.rust[0].parent, target_is_directory=True)
        relative = os.path.relpath(target, ROOT / "runtime/quantum-agent")
        self.assertEqual(backup_binary(str(target)), self.rust[0])
        self.assertEqual(backup_binary(relative), self.rust[0])

    def test_cli_invalid_usage(self):
        for args in (
            (),
            ("backup",),
            ("inspect",),
            ("inspect", "source", "result"),
            ("unknown", "source", "result"),
            ("backup", "source", "result", "extra"),
            ("backup", "source", "--unknown"),
            ("backup", "-source", "result"),
        ):
            with self.subTest(args=args):
                expected = self.cli(PYTHON, *args, status=2)
                result = self.cli(self.rust, *args, status=expected.returncode)
                self.assertEqual(result.stdout, expected.stdout)
                self.assertIn("usage:", result.stderr)
                self.assertEqual(list(self.root.iterdir()), [self.source])

    def test_cli_help_does_not_create_destination(self):
        for args in (("-h",), ("backup", "--help"), ("backup", "source", "--help")):
            with self.subTest(args=args):
                expected = self.cli(PYTHON, *args)
                result = self.cli(self.rust, *args, status=expected.returncode)
                self.assertIn("usage:", result.stdout)
                self.assertEqual(result.stderr, expected.stderr)
                self.assertEqual(list(self.root.iterdir()), [self.source])

    def test_inspect_matches_python_without_exposing_paths(self):
        (self.source / "private-note").write_bytes(b"abc")
        nested = self.source / "nested"
        nested.mkdir()
        (nested / "empty").write_bytes(b"")

        for writer, bundle in ((PYTHON, "python-bundle"), (self.rust, "rust-bundle")):
            with self.subTest(writer=writer[0]):
                self.cli(writer, "backup", "source", bundle)
                expected = self.cli(PYTHON, "inspect", bundle)
                result = self.cli(self.rust, "inspect", bundle)
                self.assertEqual(json.loads(result.stdout), json.loads(expected.stdout))
                summary = json.loads(result.stdout)
                self.assertEqual(summary["status"], "verified")
                self.assertEqual(summary["regular_files"], 2)
                self.assertEqual(summary["directories"], 2)
                self.assertEqual(summary["total_bytes"], 3)
                self.assertNotIn("private-note", result.stdout)
                self.assertNotIn("nested", result.stdout)

                manifest = self.root / bundle / "manifest.json"
                manifest.write_bytes(manifest.read_bytes() + b" ")
                failure = self.cli(self.rust, "inspect", bundle, status=1)
                self.assertEqual(failure.stdout, "")
                self.assertIn("could not verify backup", failure.stderr)
                self.assertNotIn(bundle, failure.stderr)

        missing = self.cli(self.rust, "inspect", "missing-private-bundle", status=1)
        self.assertNotIn("missing-private-bundle", missing.stderr)

    def test_cli_double_dash_paths(self):
        source = self.root / "-source"
        source.mkdir()
        (source / "file").write_bytes(b"synthetic")
        for label, command in (("python", PYTHON), ("rust", self.rust)):
            with self.subTest(command=command[0]):
                result = self.cli(command, "backup", "--", "-source", "--help")
                bundle = self.root / "--help"
                self.assertEqual(result.stdout, f"backup complete: {str(bundle.resolve())!r}\n")
                self.cli(PYTHON, "validate", "--", "-source", "--help")
                bundle.rename(self.root / f"bundle-{label}")

    def test_cli_success_stdout(self):
        names = ("ordinary", "owner's café", "both'\" and \\", "e\u0301🙂\t\r\n\x01\x7f\u2028")
        for index, name in enumerate(names):
            with self.subTest(name=name):
                expected = self.cli(PYTHON, "backup", "source", name)
                # Reuse the same destination to compare stdout byte for byte.
                (self.root / name).rename(self.root / f"python-bundle-{index}")
                result = self.cli(self.rust, "backup", "source", name)
                self.assertEqual(result.stdout, expected.stdout)
                expected = self.cli(PYTHON, "validate", "source", name)
                self.assertEqual(
                    self.cli(self.rust, "validate", "source", name).stdout, expected.stdout
                )

    def test_v1_manifest_matches_the_released_example(self):
        expected = (ROOT / "contracts/backup/workspace-v1.json").read_bytes()
        notes = self.source / "notes"
        notes.mkdir()
        note = notes / "메모.txt"
        note.write_bytes(b"abc\n")
        for index, (path, mode) in enumerate(((note, 0o640), (notes, 0o750), (self.source, 0o700))):
            path.chmod(mode)
            os.utime(path, ns=(STAMP, STAMP + index))

        for writer, reader, name in ((PYTHON, self.rust, "python"), (self.rust, PYTHON, "rust")):
            with self.subTest(writer=name):
                bundle = self.root / name
                self.cli(writer, "backup", self.source, bundle)
                self.assertEqual((bundle / "manifest.json").read_bytes(), expected)
                restored = self.root / f"from-{name}"
                self.cli(reader, "restore", bundle, restored)
                self.assertEqual((restored / "notes" / note.name).read_bytes(), b"abc\n")
                self.cli(writer, "validate", restored, bundle)

    def test_v1_round_trip(self):
        names = [".hidden", "é", "🙂", "\ue000", 'quote"\\\x7f\n']
        if sys.platform == "linux":
            names.append(os.fsdecode(b"raw-\xff"))
        for index, name in enumerate(names):
            file = self.source / name
            file.write_bytes(bytes(range(256)) * (index * 1024))
            file.chmod(0o751 if index == 1 else 0o640)
            os.utime(file, ns=(STAMP, STAMP + index))
        empty = self.source / "empty"
        empty.mkdir(mode=0o550)
        os.utime(empty, ns=(STAMP, STAMP + 12))
        # An empty directory can be read even without search permission.
        cache = self.source / "cache"
        cache.mkdir(mode=0o600)
        os.utime(cache, ns=(STAMP, STAMP + 13))
        self.source.chmod(0o555)
        os.utime(self.source, ns=(STAMP, STAMP + 16))

        self.cli(PYTHON, "backup", "source", "python-bundle")
        self.cli(self.rust, "backup", "source", "rust-bundle")
        python_bundle = self.root / "python-bundle"
        rust_bundle = self.root / "rust-bundle"
        self.assertEqual(
            (python_bundle / "manifest.json").read_bytes(),
            (rust_bundle / "manifest.json").read_bytes(),
        )
        self.cli(PYTHON, "validate", "source", rust_bundle)
        self.cli(self.rust, "validate", "source", python_bundle)
        for restore, validate, bundle, name in (
            (self.rust, PYTHON, python_bundle, "rust-restored"),
            (PYTHON, self.rust, rust_bundle, "python-restored"),
            (PYTHON, self.rust, python_bundle, "python-self-restored"),
            (self.rust, PYTHON, rust_bundle, "rust-self-restored"),
        ):
            self.cli(restore, "restore", bundle, name)
            restored = self.root / name
            self.addCleanup(restored.chmod, 0o700)
            self.cli(validate, "validate", restored, bundle)
            for entry in (".", "empty", "cache", *names):
                with self.subTest(restored=name, entry=entry):
                    original, copy = self.source / entry, restored / entry
                    self.assertEqual(copy.stat().st_mtime_ns, original.stat().st_mtime_ns)
                    self.assertEqual(
                        stat.S_IMODE(copy.stat().st_mode), stat.S_IMODE(original.stat().st_mode)
                    )
                    if copy.is_file():
                        self.assertEqual(copy.read_bytes(), original.read_bytes())
        self.no_stage()

    def test_independent_reference_rejects_another_valid_snapshot(self):
        note = self.source / "note"
        note.write_bytes(b"first")
        os.utime(note, ns=(STAMP, STAMP))
        self.cli(PYTHON, "backup", "source", "reference")
        self.cli(self.rust, "backup", "source", "same")
        note.write_bytes(b"other")
        os.utime(note, ns=(STAMP, STAMP))
        self.cli(self.rust, "backup", "source", "changed")
        for command in (PYTHON, self.rust):
            with self.subTest(command=command[0]):
                for bundle in ("reference", "same", "changed"):
                    self.cli(command, "inspect", bundle)
                self.cli(command, "validate", "reference/workspace", "same")
                mismatch = self.cli(command, "validate", "reference/workspace", "changed", status=1)
                self.assertEqual(mismatch.stdout, "")
                self.assertIn("original workspace differs from the backup", mismatch.stderr)
        self.no_stage()

    def test_refusal_and_retry(self):
        original = self.source / "file"
        original.write_bytes(b"untouched")
        (self.source / "empty").mkdir(mode=0o550)
        entry = self.source / "unsafe"
        alias = self.root / "alias"
        alias.symlink_to(self.source, target_is_directory=True)
        for source, target in (
            ("alias", "result"),
            ("alias/empty", "result"),
            ("source", "alias/result"),
            ("source", "source/result"),
            ("source", "source/../result"),
        ):
            self.cli(self.rust, "backup", source, target, status=1)
        for create in (
            lambda: entry.symlink_to(self.root / "missing"),
            lambda: os.mkfifo(entry),
            lambda: os.link(original, entry),
        ):
            create()
            self.cli(self.rust, "backup", "source", "result", status=1)
            self.assertFalse(self.result.exists())
            self.no_stage()
            entry.unlink()
        original.chmod(0o4640)
        self.cli(self.rust, "backup", "source", "result", status=1)
        original.chmod(0o640)
        self.cli(PYTHON, "backup", "source", "bundle")
        self.cli(self.rust, "validate", "bundle/workspace", "bundle", status=1)

        original_stat = original.stat()
        original.write_bytes(b"different")
        os.utime(original, ns=(original_stat.st_atime_ns, original_stat.st_mtime_ns))
        self.cli(self.rust, "validate", "source", "bundle", status=1)
        original.write_bytes(b"untouched")
        os.utime(original, ns=(original_stat.st_atime_ns, original_stat.st_mtime_ns))

        manifest = self.root / "bundle/manifest.json"
        saved = manifest.read_bytes()
        manifest.write_bytes(saved + b" ")
        self.cli(self.rust, "restore", "bundle", "result", status=1)
        self.assertFalse(self.result.exists())
        self.no_stage()
        manifest.write_bytes(saved)
        copy = self.root / "bundle/workspace/file"
        file_stat = copy.stat()
        copy.write_bytes(b"corrupted")
        os.utime(copy, ns=(file_stat.st_atime_ns, file_stat.st_mtime_ns))
        self.cli(self.rust, "restore", "bundle", "result", status=1)
        self.assertFalse(self.result.exists())
        self.no_stage()
        copy.write_bytes(b"untouched")
        os.utime(copy, ns=(file_stat.st_atime_ns, file_stat.st_mtime_ns))
        self.cli(self.rust, "restore", "bundle", "result")
        self.cli(PYTHON, "validate", "result", "bundle")
        self.assertEqual(original.read_bytes(), b"untouched")
        self.assertEqual(stat.S_IMODE(original.stat().st_mode), 0o640)
        self.no_stage()

    def test_concurrent_publication(self):
        (self.source / "file").write_bytes(b"synthetic")

        def backup(_):
            return subprocess.run(
                [*self.rust, "backup", "source", "result"],
                cwd=self.root,
                capture_output=True,
                timeout=30,
                check=False,
            ).returncode

        with ThreadPoolExecutor(max_workers=2) as pool:
            self.assertEqual(sorted(pool.map(backup, range(2))), [0, 1])
        self.cli(PYTHON, "validate", "source", "result")
        for name in ("existing-dir", "existing-file", "existing-link"):
            path = self.root / name
            if name == "existing-dir":
                path.mkdir()
            elif name == "existing-file":
                path.write_bytes(b"keep")
            else:
                path.symlink_to(self.root / "missing")
            inode = path.lstat().st_ino
            self.cli(self.rust, "restore", "result", name, status=1)
            self.assertEqual(path.lstat().st_ino, inode)
        self.no_stage()

    @contextmanager
    def paused_backup(self):
        with (self.source / "file").open("wb") as file:
            file.truncate(32 * 1024 * 1024)
        with self.paused_transfer(self.rust, "backup", "source", self.result) as child:
            yield child

    @contextmanager
    def paused_transfer(self, tool, action, source, destination):
        command = [*tool, action, source, destination]
        parent = destination.parent
        with subprocess.Popen(command, cwd=self.root, stderr=subprocess.PIPE) as child:
            try:
                deadline = time.monotonic() + 10
                while True:
                    stages = list(parent.glob(".workspace-backup-*"))
                    if stages and (action == "backup" or (stages[0] / "result/file").is_file()):
                        break
                    self.assertIsNone(child.poll())
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.001)
                child.send_signal(signal.SIGSTOP)
                _, status = os.waitpid(child.pid, os.WUNTRACED)
                self.assertTrue(os.WIFSTOPPED(status))
                self.assertEqual(stat.S_IMODE(stages[0].stat().st_mode), 0o700)
                yield child
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()

    def test_interrupted_restore_leaves_no_destination_and_allows_retry(self):
        with (self.source / "file").open("wb") as file:
            file.truncate(32 * 1024 * 1024)
        self.cli(PYTHON, "backup", "source", "bundle")
        for tool, verifier in ((self.rust, PYTHON), (PYTHON, self.rust)):
            for sig in (signal.SIGINT, signal.SIGKILL):
                with (
                    self.subTest(tool=tool[0], sig=sig),
                    tempfile.TemporaryDirectory(dir=self.root) as scratch,
                ):
                    parent = Path(scratch)
                    dest = parent / "restored"
                    with self.paused_transfer(tool, "restore", "bundle", dest) as child:
                        child.send_signal(sig)
                        if sig == signal.SIGINT:
                            child.send_signal(signal.SIGCONT)
                        _, stderr = child.communicate(timeout=30)
                        expected = 130 if sig == signal.SIGINT else -signal.SIGKILL
                        self.assertEqual(child.returncode, expected, stderr)
                    self.assertFalse(dest.exists())
                    if sig == signal.SIGINT:
                        self.assertFalse(list(parent.glob(".workspace-backup-*")))
                    # A killed process may leave private staging data. Retry without
                    # touching it and verify both copies with the other implementation.
                    self.cli(verifier, "validate", "source", "bundle")
                    self.cli(tool, "restore", "bundle", dest)
                    self.cli(verifier, "validate", dest, "bundle")

    def test_empty_destination_created_after_preflight(self):
        with self.paused_backup() as child:
            self.result.mkdir()
            inode = self.result.stat().st_ino
            child.send_signal(signal.SIGCONT)
            _, stderr = child.communicate(timeout=30)
            self.assertEqual(child.returncode, 1, stderr)
            self.assertEqual(self.result.stat().st_ino, inode)
            self.assertEqual(list(self.result.iterdir()), [])
            self.no_stage()

    def test_interruption_cleans_private_stage_and_allows_retry(self):
        with self.paused_backup() as child:
            child.send_signal(signal.SIGINT)
            child.send_signal(signal.SIGCONT)
            _, stderr = child.communicate(timeout=30)
            self.assertEqual(child.returncode, 130, stderr)
            self.assertIn(b"interrupted", stderr)
            self.assertFalse(self.result.exists())
            self.no_stage()
        self.cli(self.rust, "backup", "source", "result")
        self.cli(PYTHON, "validate", "source", "result")


if __name__ == "__main__":
    unittest.main()
