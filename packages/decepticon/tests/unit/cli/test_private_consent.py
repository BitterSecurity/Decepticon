"""Regression tests for user-facing consent. No telemetry is transmitted."""

import io
import os
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest.mock import patch

from decepticon.cli import telemetry


class ConsentTest(unittest.TestCase):
    def setUp(self) -> None:
        home = tempfile.TemporaryDirectory()
        self.addCleanup(home.cleanup)
        env = patch.dict(os.environ, {
            "DECEPTICON_HOME": home.name,
            "DECEPTICON_TELEMETRY_ENDPOINT": "https://example.invalid",
            "DECEPTICON_TELEMETRY": "off",
            "DO_NOT_TRACK": "",
            "BENCHMARK_MODE": "",
        })
        env.start()
        self.addCleanup(env.stop)

    def invoke(self, *args: str) -> str:
        output = io.StringIO()
        with redirect_stdout(output), redirect_stderr(output):
            self.assertEqual(telemetry.main(list(args)), 0)
        return output.getvalue()

    def test_explicit_off_overrides_saved_choice(self) -> None:
        result = self.invoke("enable", "basic")
        self.assertIn("Saved preference: basic", result)
        self.assertIn("Effective mode: off", result)
        self.assertNotIn("Telemetry enabled", result)

    def test_status_omits_installation_identifier(self) -> None:
        os.environ["DECEPTICON_TELEMETRY"] = "basic"
        cfg = telemetry.resolve_config()
        self.assertTrue(cfg.enabled)
        self.assertNotIn(cfg.install_id, self.invoke("status"))

    def test_preview_uses_synthetic_identity(self) -> None:
        os.environ["DECEPTICON_TELEMETRY"] = "basic"
        cfg = telemetry.resolve_config()
        with patch.object(telemetry, "TelemetrySink") as sink:
            sink.return_value.preview.return_value = {}
            self.invoke("preview")
        self.assertNotEqual(sink.call_args.args[0].install_id, cfg.install_id)

    def test_preview_does_not_pass_private_endpoint_to_renderer(self) -> None:
        os.environ["DECEPTICON_TELEMETRY_ENDPOINT"] = "https://private.invalid/path"
        with patch.object(telemetry, "TelemetrySink") as sink:
            sink.return_value.preview.return_value = {}
            self.invoke("preview")
        self.assertEqual(sink.call_args.args[0].endpoint, "https://example.invalid")

    def test_do_not_track_keeps_effective_mode_off(self) -> None:
        os.environ["DO_NOT_TRACK"] = "1"
        os.environ["DECEPTICON_TELEMETRY"] = "research"
        self.assertIn("Effective mode: off", self.invoke("enable", "basic"))
