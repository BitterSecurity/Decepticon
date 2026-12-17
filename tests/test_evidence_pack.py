"""Exercise the public evidence pack commands with synthetic local files."""

import contextlib
import hashlib
import io
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "evidence_pack.py"
FINDING = "findings/FIND-001.md"
SANITIZED = "findings/evidence/clean.txt"
ORIGINAL = "findings/evidence/unshared.txt"
REPORT = "report/summary.md"
RAW = b"SYNTHETIC-PRIVATE-CREDENTIAL"
MARKDOWN = b"---\nevidence_pointer: findings/evidence/unshared.txt\n---\n"
ACTIVE_MARKDOWN = b"![remote](https://never-fetch.invalid/example)\n<script>unused</script>\n"


class UnseekableBuffer(io.BytesIO):
    def seek(self, *args):
        raise io.UnsupportedOperation

    def tell(self):
        raise io.UnsupportedOperation


class EvidencePackTests(unittest.TestCase):
    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory(dir=Path.cwd())
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.source = self.root / "private-workspace"
        self.output = self.root / "reviewed.zip"
        self.put(FINDING, MARKDOWN)
        self.put(SANITIZED, b"[removed by operator]\n")
        self.put(ORIGINAL, RAW)
        self.put(REPORT, ACTIVE_MARKDOWN)
        self.put("plan/private.md", RAW)

    def put(self, relative: str, data: bytes) -> Path:
        path = self.source / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def cli(self, *args: str | Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-B", SCRIPT, *args],
            cwd=self.root,
            text=True,
            capture_output=True,
            timeout=5,
            check=False,
        )

    def success(self, *args: str | Path) -> dict:
        result = self.cli(*args)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def refused(self, *args: str | Path, contains: str | None = None) -> None:
        result = self.cli(*args)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        if contains is not None:
            self.assertIn(contains, result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        self.assertFalse(list(self.root.glob(".evidence-pack-*.tmp")))

    def review(self, *paths: str) -> dict:
        return self.success("review", self.source, *paths, "--workspace-stopped")

    def export_args(self, digest: str, *paths: str, output: Path | None = None) -> tuple:
        return (
            "export",
            self.source,
            output or self.output,
            *paths,
            "--workspace-stopped",
            "--accept-sha256",
            digest,
        )

    def export(self, *paths: str) -> str:
        digest = self.review(*paths)["sha256"]
        self.success(*self.export_args(digest, *paths))
        return digest

    def test_exact_pack_contains_only_reviewed_bytes_and_no_active_index(self) -> None:
        before = (self.source / SANITIZED).stat()
        preview = self.review(REPORT, SANITIZED, FINDING)
        self.assertFalse(self.output.exists())
        self.assertEqual(preview["file_count"], 3)
        self.assertEqual(
            preview["total_bytes"], len(MARKDOWN + ACTIVE_MARKDOWN + b"[removed by operator]\n")
        )
        self.assertEqual([item["path"] for item in preview["files"]], [FINDING, SANITIZED, REPORT])
        self.assertIn("Nothing is scanned or redacted", preview["privacy_warning"])
        self.assertNotIn(RAW.decode(), json.dumps(preview))
        self.assertNotIn("never-fetch.invalid", json.dumps(preview))
        self.assertNotIn(str(self.source), json.dumps(preview))

        # Reordering the same explicit selection must not invalidate review.
        self.success(*self.export_args(preview["sha256"], FINDING, SANITIZED, REPORT))
        self.assertEqual(stat.S_IMODE(self.output.stat().st_mode), 0o600)
        data = self.output.read_bytes()
        self.assertEqual(hashlib.sha256(data).hexdigest(), preview["sha256"])
        self.assertNotIn(RAW, data)
        self.assertNotIn(os.fsencode(self.source), data)
        with zipfile.ZipFile(self.output) as pack:
            self.assertEqual(
                set(pack.namelist()),
                {
                    "INDEX.md",
                    "SHA256SUMS",
                    *(f"artifacts/{p}" for p in (FINDING, SANITIZED, REPORT)),
                },
            )
            self.assertEqual(pack.read(f"artifacts/{FINDING}"), MARKDOWN)
            self.assertEqual(pack.read(f"artifacts/{REPORT}"), ACTIVE_MARKDOWN)
            self.assertEqual(pack.read(f"artifacts/{SANITIZED}"), b"[removed by operator]\n")
            index = pack.read("INDEX.md")
            self.assertIn(SANITIZED.encode(), index)
            self.assertNotIn(ORIGINAL.encode(), index)
            self.assertNotIn(b"https://", index)
            self.assertNotIn(b"<script>", index)
            manifest = pack.read("SHA256SUMS").decode().splitlines()
            for line in manifest:
                digest, name = line.split("  ", 1)
                self.assertEqual(hashlib.sha256(pack.read(name)).hexdigest(), digest)
            self.assertEqual(
                {line.split("  ", 1)[1] for line in manifest}, set(pack.namelist()) - {"SHA256SUMS"}
            )
        self.assertEqual(self.success("verify", self.output), preview)
        self.assertEqual(
            self.success("verify", self.output, "--expect-sha256", preview["sha256"]), preview
        )
        after = (self.source / SANITIZED).stat()
        self.assertEqual((before.st_mode, before.st_mtime_ns), (after.st_mode, after.st_mtime_ns))
        self.assertEqual((self.source / ORIGINAL).read_bytes(), RAW)

    def test_export_refuses_unaccepted_review_or_changed_selection_or_bytes(self) -> None:
        self.refused("review", self.source, SANITIZED, contains="--workspace-stopped")
        self.refused(
            "export",
            self.source,
            self.output,
            SANITIZED,
            "--workspace-stopped",
            contains="--accept-sha256",
        )
        digest = self.review(SANITIZED)["sha256"]
        self.refused(*self.export_args(digest, SANITIZED, REPORT), contains="review again")
        self.assertFalse(self.output.exists())
        self.put(SANITIZED, b"[another copy here]\n")
        self.refused(*self.export_args(digest, SANITIZED), contains="review again")
        self.assertFalse(self.output.exists())

    def test_verification_refuses_changes_even_when_zip_crcs_are_valid(self) -> None:
        digest = self.export(SANITIZED)
        self.refused(
            "verify", self.output, "--expect-sha256", "0" * 64, contains="expected SHA-256"
        )
        for member, data in (
            (f"artifacts/{SANITIZED}", b"swapped payload"),
            ("INDEX.md", b"<script>untrusted</script>"),
            ("SHA256SUMS", b"replaced manifest"),
        ):
            with self.subTest(member=member):
                buf = UnseekableBuffer()
                with zipfile.ZipFile(self.output) as original, zipfile.ZipFile(buf, "w") as changed:
                    for info in original.infolist():
                        changed.writestr(
                            info, data if info.filename == member else original.read(info)
                        )
                bad = self.root / "tampered.zip"
                bad.write_bytes(buf.getvalue())
                with zipfile.ZipFile(bad) as zip_only:
                    self.assertIsNone(zip_only.testzip())
                self.refused("verify", bad, contains="modified")
                self.refused("verify", bad, "--expect-sha256", digest, contains="expected SHA-256")

    def test_paths_escape_links_special_files_and_nonportable_names_are_refused(self) -> None:
        outside = self.root / "outside.txt"
        outside.write_bytes(RAW)
        subtree = self.source / "evidence"
        subtree.mkdir()
        (subtree / "link.txt").symlink_to(outside)
        (subtree / "parent").symlink_to(self.root, target_is_directory=True)
        (subtree / "inside.txt").symlink_to(self.source / SANITIZED)
        os.link(outside, subtree / "hard.txt")
        os.mkfifo(subtree / "pipe")
        symlink_root = self.root / "linked-workspace"
        symlink_root.symlink_to(self.source, target_is_directory=True)
        self.refused("review", symlink_root, SANITIZED, "--workspace-stopped")
        for path in (
            str(outside),
            "../outside.txt",
            "plan/private.md",
            "findings/evidence/",
            "findings/evidence",
            "evidence/../../outside.txt",
            "evidence/%2e%2e/outside.txt",
            "evidence//other.txt",
            "evidence/parent/outside.txt",
            "evidence/link.txt",
            "evidence/inside.txt",
            "evidence/hard.txt",
            "evidence/pipe",
            "evidence/.env",
            "evidence/lpt1.txt",
            "evidence/name.",
            "evidence/a b.txt",
            "https://never-fetch.invalid/example",
            "evidence/[link](example).txt",
        ):
            with self.subTest(path=path):
                self.refused("review", self.source, path, "--workspace-stopped")
        self.refused(
            "review", self.source, SANITIZED, SANITIZED, "--workspace-stopped", contains="duplicate"
        )
        self.put("evidence/Upper/one.txt", b"one")
        self.put("evidence/upper/two.txt", b"two")
        self.refused(
            "review",
            self.source,
            "evidence/Upper/one.txt",
            "evidence/upper/two.txt",
            "--workspace-stopped",
            contains="collision",
        )

    def test_pack_verifier_refuses_an_escaping_archive_name(self) -> None:
        self.export(SANITIZED)
        buf = UnseekableBuffer()
        with zipfile.ZipFile(self.output) as original, zipfile.ZipFile(buf, "w") as forged:
            forged.writestr("artifacts/evidence/../../outside.txt", RAW)
            forged.writestr("INDEX.md", original.read("INDEX.md"))
            forged.writestr("SHA256SUMS", original.read("SHA256SUMS"))
        self.output.write_bytes(buf.getvalue())
        self.refused("verify", self.output, contains="not a portable relative filename")
        self.assertFalse((self.root / "outside.txt").exists())

    def test_preexisting_output_and_workspace_destinations_are_not_touched(self) -> None:
        digest = self.review(SANITIZED)["sha256"]
        self.output.write_bytes(b"keep me")
        self.refused(*self.export_args(digest, SANITIZED), contains="already exists")
        self.assertEqual(self.output.read_bytes(), b"keep me")
        dangling = self.root / "dangling.zip"
        dangling.symlink_to(self.root / "missing")
        self.refused(
            *self.export_args(digest, SANITIZED, output=dangling), contains="already exists"
        )
        self.assertTrue(dangling.is_symlink())
        self.assertFalse(dangling.exists())
        self.refused("verify", dangling, contains="no links")
        internal = self.source / "findings" / "pack.zip"
        self.refused(*self.export_args(digest, SANITIZED, output=internal), contains="outside")
        self.assertFalse(internal.exists())
        alias = self.root / "alias"
        alias.symlink_to(self.source, target_is_directory=True)
        self.refused(*self.export_args(digest, SANITIZED, output=alias / "pack.zip"))
        self.assertFalse((self.source / "pack.zip").exists())

    def test_publication_race_leaves_competing_output_intact(self) -> None:
        from scripts import evidence_pack

        digest = self.review(SANITIZED)["sha256"]
        link = os.link

        def competing_create(*args, **kwargs):
            self.output.write_bytes(b"competing output")
            return link(*args, **kwargs)

        args = [str(SCRIPT), *map(str, self.export_args(digest, SANITIZED))]
        with (
            patch.object(sys, "argv", args),
            patch.object(evidence_pack.os, "link", competing_create),
            contextlib.redirect_stderr(io.StringIO()),
        ):
            self.assertEqual(evidence_pack.main(), 1)
        self.assertEqual(self.output.read_bytes(), b"competing output")
        self.assertFalse(list(self.root.glob(".evidence-pack-*.tmp")))


if __name__ == "__main__":
    unittest.main()
