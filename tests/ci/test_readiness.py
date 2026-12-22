import importlib.util
import pathlib
import unittest
from unittest.mock import patch

PATH = pathlib.Path(__file__).resolve().parents[2] / "scripts/maintenance/readiness.py"
spec = importlib.util.spec_from_file_location("readiness", PATH)
readiness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(readiness)


def pr(number: int, head: str, base: str = "main", **overrides: object) -> dict:
    return {
        "number": number,
        "headRefName": head,
        "baseRefName": base,
        "isCrossRepository": False,
        "isDraft": False,
        "reviewDecision": "",
        **overrides,
    }


class ReadinessTests(unittest.TestCase):
    def test_fork_branch_does_not_create_dependency(self) -> None:
        pulls = [pr(1, "feature", isCrossRepository=True), pr(2, "next", "feature")]
        rows = readiness.classify_prs(pulls)
        self.assertNotIn("depends", rows[2])
        self.assertIn("no open parent", rows[2])

    def test_cycles_orphan_and_review_decision(self) -> None:
        pulls = [
            pr(1, "one", "two", isDraft=True),
            pr(2, "two", "one", reviewDecision="CHANGES_REQUESTED"),
            pr(3, "three", "deleted", body="Depends on #1"),
        ]
        rows = readiness.classify_prs(pulls)
        self.assertIn("cycle", rows[1])
        self.assertIn("cycle", rows[2])
        self.assertIn("draft", rows[1])
        self.assertNotIn("changes requested", rows[1])
        self.assertIn("changes requested", rows[2])
        self.assertIn("no open parent", rows[3])
        self.assertIn("depends on [#1]", rows[3])
        self.assertNotIn("cycle", rows[3])

    def test_explicit_dependencies_only(self) -> None:
        self.assertEqual(readiness.dependencies({"body": "See #5\nDepends on #7, #8"}), {7, 8})

    def test_pagination_and_invalid_pages(self) -> None:
        with patch.object(readiness.subprocess, "check_output") as request:
            request.return_value = "[1,2]\n[3]"
            self.assertEqual(readiness.api("endpoint", True), [1, 2, 3])
            for raw in ('{"unexpected": []}', "", "[1]\nnull"):
                request.return_value = raw
                with self.assertRaises(RuntimeError):
                    readiness.api("endpoint", True)


if __name__ == "__main__":
    unittest.main()
