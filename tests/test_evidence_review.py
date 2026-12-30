"""Offline receipt and disposable preview tests with synthetic files."""

import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PACK = ROOT / "scripts" / "evidence_pack.py"
REVIEW = ROOT / "scripts" / "evidence_review.py"


def sha(data):
    return hashlib.sha256(data).hexdigest()


class EvidenceReviewTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.workspace = self.root / "workspace"
        (self.workspace / "findings").mkdir(parents=True)
        self.revision = self.workspace / "findings" / "report.md"
        self.revision.write_bytes(b"reviewed revision")
        self.artifact = self.workspace / "findings" / "artifact.txt"
        self.artifact.write_bytes(b"reviewed artifact")
        self.capture = self.root / "capture.txt"
        self.capture.write_bytes(b"disposable capture")
        self.archive = self.root / "pack.zip"
        self.receipt = self.root / "receipt.json"
        reviewed = self.run_cli(
            PACK, "review", self.workspace, "findings/artifact.txt", "--workspace-stopped"
        )
        self.digest = json.loads(reviewed.stdout)["sha256"]
        self.run_cli(
            PACK,
            "export",
            self.workspace,
            self.archive,
            "findings/artifact.txt",
            "--workspace-stopped",
            "--accept-sha256",
            self.digest,
        )

    def run_cli(self, script, *args, ok=True):
        result = subprocess.run(
            [sys.executable, str(script), *(str(arg) for arg in args)],
            capture_output=True,
            text=True,
            cwd=ROOT,
        )
        if ok:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0)
        return result

    def create(self, *extra, ok=True, digest=None, revision_digest=None):
        return self.run_cli(
            REVIEW,
            "create",
            self.archive,
            self.revision,
            self.receipt,
            "--expect-pack-sha256",
            digest or self.digest,
            "--expect-revision-sha256",
            revision_digest or sha(b"reviewed revision"),
            *extra,
            ok=ok,
        )

    def status(self, revision=None, ok=True):
        result = self.run_cli(
            REVIEW, "status", self.receipt, self.archive, revision or self.revision, ok=ok
        )
        return json.loads(result.stdout) if ok else result

    def preview(self, path, date="2030-01-01"):
        return json.loads(
            self.run_cli(
                REVIEW, "preview-expiry", self.receipt, self.archive, path, "--as-of", date
            ).stdout
        )

    def test_revision_lifecycle_and_portable_receipt(self):
        self.create()
        stored = self.receipt.read_text()
        self.assertNotIn(str(self.root), stored)
        self.assertNotIn("reviewed revision", stored)
        self.assertEqual(self.status()["status"], "same")
        self.revision.write_bytes(b"changed")
        self.assertEqual(self.status()["status"], "different")
        self.revision.unlink()
        self.assertEqual(self.status()["status"], "missing")

    def test_pack_and_revision_must_match_and_receipt_is_not_overwritten(self):
        self.create(digest="0" * 64, ok=False)
        self.create(revision_digest="0" * 64, ok=False)
        self.assertFalse(self.receipt.exists())
        self.create()
        original = self.receipt.read_bytes()
        self.create(ok=False)
        self.assertEqual(self.receipt.read_bytes(), original)
        data = bytearray(self.archive.read_bytes())
        data[50] ^= 1
        self.archive.write_bytes(data)
        self.status(ok=False)
        self.receipt.unlink()
        self.create(ok=False)
        self.assertFalse(self.receipt.exists())

    def test_receipt_pack_digest_and_unsafe_destination_are_refused(self):
        link = self.root / "linked-directory"
        link.symlink_to(self.root, target_is_directory=True)
        original = self.receipt
        self.receipt = link / "receipt.json"
        self.create(ok=False)
        self.receipt = original
        self.create()
        data = json.loads(self.receipt.read_text())
        data["pack_sha256"] = "0" * 64
        self.receipt.write_text(json.dumps(data))
        self.status(ok=False)

    def test_unsafe_links_are_refused(self):
        self.create()
        link = self.root / "link"
        link.symlink_to(self.revision)
        self.status(link, ok=False)
        self.revision.unlink()
        self.revision.symlink_to(self.artifact)
        self.status(ok=False)
        self.archive.unlink()
        self.archive.symlink_to(self.artifact)
        self.status(ok=False)
        self.receipt.unlink()
        self.create(ok=False)

    def test_expiry_is_preview_only_and_never_marks_reviewed_bytes(self):
        self.create("--disposable-capture", self.capture, "--expires", "2029-12-31")
        self.assertEqual(
            self.preview(self.capture, "2029-12-30"), {"deleted": False, "eligible": False}
        )
        self.assertEqual(self.preview(self.capture), {"deleted": False, "eligible": True})
        for protected in (self.archive, self.revision, self.artifact):
            self.assertFalse(self.preview(protected)["eligible"])
            self.assertTrue(protected.exists())
        self.assertEqual(self.capture.read_bytes(), b"disposable capture")
        self.capture.write_bytes(b"changed")
        self.assertFalse(self.preview(self.capture)["eligible"])

    def test_reviewed_bytes_cannot_be_classified_as_disposable(self):
        for protected in (self.archive, self.revision, self.artifact):
            self.create("--disposable-capture", protected, "--expires", "2029-12-31", ok=False)
            self.assertFalse(self.receipt.exists())

    def test_unclassified_receipt_has_no_eligible_capture(self):
        self.create()
        self.assertFalse(self.preview(self.capture)["eligible"])


if __name__ == "__main__":
    unittest.main()
