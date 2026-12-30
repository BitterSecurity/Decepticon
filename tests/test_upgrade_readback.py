"""Exercise the installed rollback verdict without Docker or real user data."""

import unittest
from pathlib import Path
from unittest.mock import Mock

from scripts.qualification.v222_upgrade_rollback import Proof


class RollbackReadbackTests(unittest.TestCase):
    def test_rollback_requires_the_original_ordered_conversation(self):
        expected = [["human", "candidate question"], ["ai", "answer"]]
        for messages, passed in (
            ([], False),
            (expected[:1], False),
            (expected[::-1], False),
            ([["human", "other thread"], expected[1]], False),
            ([["ai", "candidate question"], expected[1]], False),
            (expected, True),
        ):
            with self.subTest(messages=messages):
                proof = Proof.__new__(Proof)
                proof.checks = []
                proof.candidate_thread = "candidate"
                proof.candidate_conversation = {"status": 200, "messages": expected}
                proof.candidate_target_fingerprint = {}
                proof.probe_reverse_state = Mock()
                install = Mock(home=Path("."))
                install.serve.return_value = install.run.return_value = (0, "")
                install.request.side_effect = [
                    (
                        200,
                        {"values": {"messages": [{"type": t, "content": c} for t, c in messages]}},
                    ),
                    (200, {"thread_id": "new"}),
                ]
                proof.verify_old("rollback-from-backup", install, {"threads": {}, "workspace": {}})
                self.assertEqual(all(check["passed"] for check in proof.checks), passed)
