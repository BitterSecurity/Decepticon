"""Offline privacy checks using empty input and synthetic file contents."""

import io
import os
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

import export_corpus
import redact_corpus
from private_output import create_private_output


class PrivateOutputs(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.src = self.root / "source"
        self.src.write_text("", encoding="utf-8")
        self.enterContext(
            patch.dict(
                os.environ,
                {
                    "POSTHOG_CLI_API_KEY": "fixture",
                    "POSTHOG_CLI_PROJECT_ID": "fixture",
                    "DECEPTICON_LLM__PROXY_URL": "https://example.invalid",
                    "DECEPTICON_LLM__PROXY_API_KEY": "fixture",
                },
                clear=True,
            )
        )
        self.enterContext(patch.object(export_corpus, "_query", return_value=[]))
        self.stderr = self.enterContext(redirect_stderr(io.StringIO()))
        self.stdout = self.enterContext(redirect_stdout(io.StringIO()))

    def redact(self, out, quarantine):
        return redact_corpus.main(
            ["--in", str(self.src), "--out", str(out), "--quarantine", str(quarantine)]
        )

    @unittest.skipUnless(os.name == "posix", "POSIX permission bits")
    def test_private_even_with_permissive_umask(self):
        raw, clean, rejected = [self.root / name for name in ("raw", "clean", "rejected")]
        previous = os.umask(0)
        try:
            self.assertEqual(export_corpus.main(["--out", str(raw)]), 0)
            self.assertEqual(self.redact(clean, rejected), 0)
        finally:
            os.umask(previous)
        for path in raw, clean, rejected:
            with self.subTest(file=path.name):
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)

    def test_existing_export_survives(self):
        path = self.root / "private-name"
        path.write_bytes(b"keep")
        result = export_corpus.main(["--out", str(path)])
        self.assertEqual(path.read_bytes(), b"keep")
        self.assertNotEqual(result, 0)
        self.assertNotIn(path.name, self.stderr.getvalue())

    @unittest.skipUnless(os.name == "posix", "symlink fixture")
    def test_quarantine_does_not_follow_links(self):
        target = self.root / "original"
        target.write_bytes(b"keep")
        link = self.root / "link"
        link.symlink_to(target)
        result = self.redact(self.root / "clean", link)
        self.assertEqual(target.read_bytes(), b"keep")
        self.assertNotEqual(result, 0)

    def test_reject_input_and_output_aliases(self):
        self.assertNotEqual(self.redact(self.src, self.root / "quarantine"), 0)
        path = self.root / "same"
        self.assertNotEqual(self.redact(path, path), 0)

    def test_close_on_failed_write(self):
        with self.assertRaises(OSError):
            with create_private_output(str(self.root / "failed")) as stream:
                raise OSError("synthetic failure")
        self.assertTrue(stream.closed)

    def test_stdout_remains_open(self):
        self.assertEqual(export_corpus.main([]), 0)
        self.assertEqual(redact_corpus.main(["--in", str(self.src)]), 0)
        self.assertFalse(self.stdout.closed)


if __name__ == "__main__":
    unittest.main()
