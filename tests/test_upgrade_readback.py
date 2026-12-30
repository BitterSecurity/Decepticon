"""Exercise the installed rollback verdict without Docker or real user data."""

import unittest
from contextlib import redirect_stdout
from io import StringIO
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
                with redirect_stdout(StringIO()):
                    proof.verify_old(
                        "rollback-from-backup", install, {"threads": {}, "workspace": {}}
                    )
                self.assertEqual(all(check["passed"] for check in proof.checks), passed)

    def test_seed_rejects_missing_history_even_after_successful_run(self):
        from scripts.qualification.v222_upgrade_rollback import ANSWER, QUESTION

        expected = [{"type": "human", "content": QUESTION}, {"type": "ai", "content": ANSWER}]
        for messages in ([], expected[:1], expected[::-1], expected):
            with self.subTest(messages=messages), redirect_stdout(StringIO()):
                proof = Proof.__new__(Proof)
                proof.checks = []
                proof.args = Mock(dataset="conversation")
                proof.install = Mock(home=Path("/nonexistent"))
                proof.install.serve.return_value = (0, "")
                proof.install.request.side_effect = [
                    (200, [{"graph_id": "decepticon", "assistant_id": "assistant"}]),
                    (200, {"thread_id": "original"}),
                    (200, {"answer": ANSWER}),
                    (200, {"values": {"messages": messages}}),
                ]
                if messages == expected:
                    self.assertIn("original", proof.seed()["threads"])
                else:
                    with self.assertRaisesRegex(RuntimeError, "exact seeded conversation"):
                        proof.seed()

    def test_plan_requires_exact_counts_and_keeps_secrets_out_of_arguments(self):
        from unittest.mock import patch

        proof = Proof.__new__(Proof)
        proof.project = "dcrollback123456"
        proof.restored_project = proof.project + "b"
        proof.args = Mock(tag="3.0.0-dev")
        proof.install = Mock(root=Path("."))
        proof.install.process_env.return_value = {}
        proof.install.env = dict.fromkeys(
            [
                "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX",
                "QUANTUM_STORE_JOURNAL_KEY_HEX",
                "QUANTUM_CRON_AUTH_KEY_HEX",
                "POSTGRES_PASSWORD",
            ],
            "synthetic-private-value",
        )
        expected = (
            b"re-entry plan: 1 independent new thread(s), 0 terminal run(s); no re-entry writes"
        )
        collision = "new SOURCE thread collides with target data"
        for code, output, error, verdict in (
            (0, expected, b"", "eligible"),
            (0, expected.replace(b"1 independent", b"2 independent"), b"", "unexpected plan"),
            (0, b"", b"", "unexpected plan"),
            (1, expected, b"synthetic-private-value", "unclassified planner failure (exit 1)"),
            (1, b"", f"python_checkpoint_migrate: {collision}".encode(), collision),
        ):
            with self.subTest(verdict=verdict), patch("subprocess.run") as run:
                run.return_value = Mock(returncode=code, stdout=output, stderr=error)
                self.assertEqual(proof.run_reentry_plan(), verdict)
                args = run.call_args.args[0]
                self.assertNotIn("synthetic-private-value", str(args))
                self.assertIn(
                    "type=volume,src=dcrollback123456b_langgraph_data,dst=/baseline,readonly", args
                )
                self.assertIn(
                    "type=volume,src=dcrollback123456_langgraph_data,dst=/source,readonly", args
                )
                self.assertIn("default_transaction_read_only%3Don", args[-1])

    def test_planner_diagnostics_never_repeat_input(self):
        prefix = b"python_checkpoint_migrate: "
        for message, category in (
            (
                b"decode failed: /tmp/secret: unsupported pickle reduce secret",
                "unsupported pickle reduce",
            ),
            (b"1 unsupported thread(s) (secret: unsupported key secret)", "unsupported key"),
            (b"secret", "unmapped helper error"),
        ):
            self.assertEqual(
                Proof.planner_failure(prefix + message, 1), f"planner refused: {category}"
            )
