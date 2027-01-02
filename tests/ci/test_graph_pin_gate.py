"""A changed saved-run graph pin must block a same-major release candidate."""

import base64
import importlib.util
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, main
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/maintenance/graph_pin_gate.py"
spec = importlib.util.spec_from_file_location("graph_pin_gate", SCRIPT)
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class GraphPinGateTests(TestCase):
    def run_candidate(self, candidate: str, old: str, new: str) -> None:
        with TemporaryDirectory() as directory:
            root = Path(directory)
            pin_path = root / "runtime/quantum-agent/assets/work_graph_pin.sha256"
            pin_path.parent.mkdir(parents=True)
            pin_path.write_text(new + "\n")

            def response(endpoint: str) -> dict[str, str]:
                if endpoint.endswith("/releases/latest"):
                    return {"tag_name": "v3.0.0"}
                tag = endpoint.rsplit("ref=", 1)[-1]
                pin = new if tag == candidate else old
                return {
                    "encoding": "base64",
                    "content": base64.b64encode((pin + "\n").encode()).decode(),
                }

            with (
                patch.object(gate, "ROOT", root),
                patch.object(gate, "api_json", side_effect=response),
                patch.dict(
                    gate.os.environ,
                    {
                        "GITHUB_REF_NAME": candidate,
                        "GITHUB_REPOSITORY": "BitterSecurity/Decepticon",
                    },
                ),
            ):
                gate.main()

    def test_matching_pin_passes_same_major(self) -> None:
        self.run_candidate("v3.0.1", "a" * 64, "a" * 64)

    def test_changed_pin_blocks_same_major(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "saved-run graph pin changed"):
            self.run_candidate("v3.0.1", "a" * 64, "b" * 64)

    def test_major_release_requires_separate_migration_review(self) -> None:
        self.run_candidate("v4.0.0", "a" * 64, "b" * 64)

    def test_local_pin_must_match_tagged_source(self) -> None:
        with TemporaryDirectory() as directory:
            root = Path(directory)
            pin_path = root / "runtime/quantum-agent/assets/work_graph_pin.sha256"
            pin_path.parent.mkdir(parents=True)
            pin_path.write_text("b" * 64 + "\n")
            content = base64.b64encode(("a" * 64 + "\n").encode()).decode()
            with (
                patch.object(gate, "ROOT", root),
                patch.object(
                    gate,
                    "api_json",
                    side_effect=[
                        {"tag_name": "v3.0.0"},
                        {"encoding": "base64", "content": content},
                    ],
                ),
                patch.dict(
                    gate.os.environ,
                    {"GITHUB_REF_NAME": "v3.0.1", "GITHUB_REPOSITORY": "BitterSecurity/Decepticon"},
                ),
            ):
                with self.assertRaisesRegex(RuntimeError, "tagged source"):
                    gate.main()


if __name__ == "__main__":
    main()
