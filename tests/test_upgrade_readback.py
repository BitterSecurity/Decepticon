"""Exercise the installed rollback verdict without Docker or real user data."""

import unittest
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from unittest.mock import Mock

from scripts.qualification.v222_upgrade_rollback import QUESTION, Proof, session_metadata


class CleanupTests(unittest.TestCase):
    def test_collision_or_failed_inventory_never_authorizes_cleanup(self):
        from tempfile import TemporaryDirectory
        from unittest.mock import patch

        for case in ("path", "volume", "daemon"):
            with self.subTest(case=case), TemporaryDirectory() as root, redirect_stdout(StringIO()):
                proof = Proof(Mock(report_dir=root, keep=False))
                proof.install.root = Path(root) / "disposable"
                if case == "path":
                    proof.install.root.mkdir()
                with patch("subprocess.check_output") as query, patch("subprocess.run") as remove:
                    query.side_effect = (
                        OSError("private-value") if case == "daemon" else ["", "old", ""]
                    )
                    with self.assertRaises((OSError, RuntimeError)):
                        proof.prepare_project(proof.project, proof.install)
                    proof.cleanup()
                    remove.assert_not_called()
                    self.assertEqual(proof.prepared, {})

    def test_cleanup_requires_successful_deletion_and_empty_recheck(self):
        from tempfile import TemporaryDirectory
        from unittest.mock import patch

        for case in ("ok", "keep", "remove-failed", "residue", "daemon", "changed", "stop-failed"):
            with (
                self.subTest(case=case),
                TemporaryDirectory() as root,
                redirect_stdout(StringIO()) as log,
            ):
                proof = Proof(Mock(report_dir=root, keep=case == "keep"))
                proof.install.root = Path(root) / "disposable"
                with (
                    patch("subprocess.check_output", return_value="") as query,
                    patch("subprocess.run") as remove,
                ):
                    proof.prepare_project(proof.project, proof.install)
                    query.reset_mock()
                    query.side_effect = [
                        "",
                        "private-volume",
                        "",
                        "",
                        "private-volume" if case == "residue" else "",
                        "",
                    ]
                    if case == "daemon":
                        query.side_effect = OSError("private-value")
                    if case in ("changed", "stop-failed"):
                        proof.install.launcher = proof.install.root / "launcher"
                        proof.install.launcher.touch()
                        proof.install.home = proof.install.root
                        stack = "private-value" if case == "changed" else proof.project
                        (proof.install.home / ".env").write_text(
                            f"DECEPTICON_STACK_NAME={stack}\nDECEPTICON_COMPOSE_PROJECT={proof.project}\n"
                        )
                        proof.install.stop = Mock(return_value=1)
                    remove.return_value.returncode = int(case == "remove-failed")
                    proof.cleanup()
                    if case == "changed":
                        proof.install.stop.assert_not_called()
                    if case == "stop-failed":
                        proof.install.stop.assert_called_once_with("final-stop")
                    if case in ("keep", "daemon"):
                        remove.assert_not_called()
                    else:
                        self.assertEqual(remove.call_count, 1)
                        self.assertEqual(
                            remove.call_args.args[0], ["docker", "volume", "rm", "private-volume"]
                        )
                    for call in query.call_args_list:
                        self.assertEqual(
                            call.args[0][-1], f"label=com.docker.compose.project={proof.project}"
                        )
                    self.assertEqual(
                        proof.outcome()[0], "passed" if case in ("ok", "keep") else "failed"
                    )
                    self.assertNotIn("private-", log.getvalue() + str(proof.checks))


class LegacyDecisionTests(unittest.TestCase):
    def test_only_measured_refusal_blocks_instead_of_failing(self):
        from tempfile import TemporaryDirectory

        from scripts.qualification.v222_upgrade_rollback import ENGAGEMENT

        denial = "existing workspace scope needs explicit operator approval"
        for case in (
            "refused",
            "other-error",
            "unexpected-start",
            "crash",
            "trusted",
            "link",
            "prior",
            "service",
            "docker-error",
            "changed",
        ):
            with self.subTest(case=case), TemporaryDirectory() as root, redirect_stdout(StringIO()):
                proof = Proof.__new__(Proof)
                proof.args = Mock(workspace="legacy")
                proof.checks = []
                proof.project = "isolated"
                proof.source_sha256 = {"before": {"file": "saved"}}
                proof.source_hashes = Mock(
                    return_value={"file": "changed" if case == "changed" else "saved"}
                )
                install = proof.install = Mock(home=Path(root), env={})
                trusted = install.home / "trusted" / ENGAGEMENT / "roe.json"
                trusted.parent.mkdir(parents=True)
                if case == "prior":
                    trusted.write_text("private")

                def serve(label):
                    if case == "trusted":
                        trusted.write_text("private")
                    if case == "link":
                        trusted.symlink_to("missing")
                    return {"unexpected-start": 0, "crash": -9}.get(
                        case, 1
                    ), "private" if case == "other-error" else denial

                install.serve.side_effect = serve
                install.run.return_value = (
                    1 if case == "docker-error" else 0,
                    "private" if case == "service" else "",
                )
                if case in ("other-error", "unexpected-start", "crash", "prior"):
                    with self.assertRaises(RuntimeError):
                        proof.start_candidate()
                    if case == "prior":
                        install.serve.assert_not_called()
                else:
                    self.assertFalse(proof.start_candidate())
                    proof.probe_candidate({"env": {}, "workspace": {}}, False, True)
                    install.request.assert_not_called()
                    self.assertEqual(sum(bool(c.get("blocked")) for c in proof.checks), 2)
                    self.assertTrue(
                        all(c["passed"] is False for c in proof.checks if c.get("blocked"))
                    )
                    self.assertIn(
                        "label=com.docker.compose.project=isolated", install.run.call_args.args[1]
                    )
                self.assertEqual(
                    proof.outcome(), ("blocked", 2) if case == "refused" else ("failed", 1)
                )
                self.assertNotIn("private", str(proof.checks))

    def test_unexpected_exception_cannot_publish_a_partial_success(self):
        import json
        from tempfile import TemporaryDirectory
        from unittest.mock import patch

        with (
            TemporaryDirectory() as root,
            patch("scripts.qualification.v222_upgrade_rollback.Install") as install,
            redirect_stdout(StringIO()) as log,
        ):
            install.return_value.launcher.exists.return_value = False
            proof = Proof(
                Mock(
                    report_dir=root,
                    keep=True,
                    round_trip=False,
                    start_fresh=False,
                    dataset="conversation",
                    workspace="unscoped",
                    restart_before_upgrade=False,
                    tag="test",
                )
            )
            proof.check("seed", "initial check", True)
            proof.inspect_candidate_images = Mock(side_effect=KeyError("private-value"))
            with self.assertRaises(KeyError):
                proof.run()
            raw = (Path(root) / "report.json").read_text()
            self.assertNotIn("private-value", raw + log.getvalue())
            self.assertEqual(json.loads(raw)["outcome"], "failed")

    def test_unknown_or_empty_evidence_never_passes(self):
        proof = Proof.__new__(Proof)
        for checks in (
            [],
            [{}],
            [{"passed": None}],
            [{"passed": "unknown"}],
            [{"passed": False}, {"passed": False, "blocked": True}],
        ):
            proof.checks = checks
            self.assertEqual(proof.outcome(), ("failed", 1))
        proof.checks = [{"passed": True}]
        self.assertEqual(proof.outcome(), ("passed", 0))
        with redirect_stdout(StringIO()) as log:
            self.assertFalse(proof.check("qualification", "status", "private-unknown"))
        self.assertNotIn("private", log.getvalue() + str(proof.checks))
        self.assertEqual(proof.outcome(), ("failed", 1))


def session_responses(thread, question):
    def row():
        return {"thread_id": thread, "metadata": session_metadata(question)}

    return [(200, row()), (200, [row()])]


class CandidateRestartTests(unittest.TestCase):
    def test_session_requires_matching_direct_and_filtered_results(self):
        from scripts.qualification.v222_upgrade_rollback import ENGAGEMENT

        for case in (
            "valid",
            "assistant",
            "workspace",
            "engagement",
            "duplicate",
            "wrong",
            "status",
            "malformed",
            "empty",
        ):
            with self.subTest(case=case), redirect_stdout(StringIO()) as log:
                proof = Proof.__new__(Proof)
                proof.checks = []
                proof.install = Mock()
                responses = session_responses("old", QUESTION)
                direct = responses[0][1]
                rows = responses[1][1]
                if case == "assistant":
                    direct["metadata"]["assistantId"] = "private-agent"
                elif case == "workspace":
                    rows[0]["metadata"]["workspace_path"] = "private-workspace"
                elif case == "engagement":
                    del rows[0]["metadata"]["engagement_name"]
                elif case == "duplicate":
                    rows.append(rows[0])
                elif case == "wrong":
                    direct["thread_id"] = "private-id"
                elif case == "status":
                    responses[1] = (403, rows)
                elif case == "malformed":
                    responses[0] = (200, None)
                elif case == "empty":
                    rows.clear()
                else:
                    rows.append({"thread_id": "other"})
                    direct["metadata"]["extra"] = "private-extra"
                proof.install.request.side_effect = responses
                if case == "valid":
                    proof.check_session("upgrade", "old", QUESTION, "private-token")
                    lookup, search = proof.install.request.call_args_list
                    self.assertEqual(lookup.args, ("GET", "/threads/old"))
                    self.assertEqual(search.args[:2], ("POST", "/threads/search"))
                    self.assertEqual(search.args[2]["metadata"], {"engagement_name": ENGAGEMENT})
                else:
                    with self.assertRaises(RuntimeError):
                        proof.check_session("upgrade", "old", QUESTION, "private-token")
                self.assertNotIn("private-", str(proof.checks) + log.getvalue())

    def test_gateway_is_required_before_installation(self):
        from unittest.mock import patch

        from scripts.qualification.v222_upgrade_rollback import REQUIRED_CANDIDATE_IMAGES

        self.assertIn("openshell-gateway", REQUIRED_CANDIDATE_IMAGES)
        proof = Proof.__new__(Proof)
        proof.checks = []
        proof.args = Mock(tag="test")

        def inspect(argv, **kwargs):
            missing = argv[-1].endswith("decepticon-openshell-gateway:test")
            return Mock(
                returncode=int(missing), stdout="sha256:" + "a" * 64, stderr="private-value"
            )

        with patch("subprocess.run", side_effect=inspect), redirect_stdout(StringIO()) as log:
            with self.assertRaisesRegex(RuntimeError, "openshell-gateway"):
                proof.inspect_candidate_images()
            self.assertEqual(proof.outcome(), ("failed", 1))
            self.assertNotIn("private-value", log.getvalue() + str(proof.checks))

    def test_startup_failure_reports_only_known_stages(self):
        for message, stage in [
            ("start services: private-value", "start services"),
            ("service readiness: private-value", "service readiness"),
            ("private-value", "unclassified"),
        ]:
            with self.subTest(stage=stage), redirect_stdout(StringIO()) as log:
                proof = Proof.__new__(Proof)
                proof.checks = []
                proof.args = Mock(workspace="unscoped")
                proof.install = Mock()
                proof.install.serve.return_value = (1, message)
                self.assertFalse(proof.start_candidate())
                self.assertEqual(proof.outcome(), ("failed", 1))
                self.assertEqual(proof.checks[-1]["detail"]["stage"], stage)
                self.assertNotIn("private-value", log.getvalue() + str(proof.checks))

    def test_candidate_requires_a_listed_assistant_and_exact_reply(self):
        from scripts.qualification.v222_upgrade_rollback import ANSWER, CANDIDATE_QUESTION

        agent = {"graph_id": "decepticon", "assistant_id": "listed"}
        question = {"type": "human", "content": CANDIDATE_QUESTION}
        reply = {"type": "ai", "content": ANSWER}
        valid = {"messages": [question, reply]}
        for inventory, result, expected in [
            ([agent], valid, True),
            ([], valid, False),
            ([{}], valid, False),
            ({"error": "private-value"}, valid, False),
            ([agent], {"error": "private-value " + ANSWER}, False),
            ([agent], {"metadata": {"answer": ANSWER}}, False),
            ([agent], {**valid, "__error__": "private-value"}, False),
            ([agent], {**valid, "__interrupt__": [1]}, False),
            ([agent], {"messages": [question, dict(reply, type="human")]}, False),
            ([agent], {"messages": [dict(question, content="other"), reply]}, False),
            ([agent], {"messages": [question, dict(reply, content=ANSWER + " other")]}, False),
            ([agent], {"messages": [question, reply, reply]}, False),
        ]:
            with (
                self.subTest(inventory=inventory, result=result),
                redirect_stdout(StringIO()) as log,
            ):
                proof = Proof.__new__(Proof)
                proof.checks, proof.diagnostics, proof.candidate_state = [], [], {}
                proof.install = Mock(
                    home=Path("/nonexistent"), env={"DECEPTICON_QUANTUM_API_TOKEN": "test"}
                )
                proof.install.request.side_effect = [
                    (200, {}),
                    (401, {}),
                    (200, inventory),
                    (200, {"thread_id": "new"}),
                    (200, result),
                    *session_responses("new", CANDIDATE_QUESTION),
                    (200, {"values": valid}),
                    (200, {"values": valid}),
                ]
                proof.target_thread_fingerprint = Mock(return_value={})
                proof.probe_candidate({"env": {}, "workspace": {}, "threads": {}}, True, True)
                self.assertEqual(proof.outcome()[0], "passed" if expected else "failed")
                if inventory != [agent]:
                    self.assertEqual(proof.install.request.call_count, 3)
                self.assertNotIn("private-value", log.getvalue() + str(proof.checks))

    def test_decline_checks_session_lookup_and_exact_fresh_list(self):
        old = {"thread_id": "private-old", "metadata": {"title": "private-title"}}
        new = {"thread_id": "private-new"}
        for lookup, search, rows, restarted, expected in [
            (404, 200, [], False, True),
            (404, 200, [new], True, True),
            (200, 200, [], False, False),
            (403, 200, [], False, False),
            (404, 401, [], False, False),
            (404, 200, [old], False, False),
            (404, 200, [new, old], True, False),
            (404, 200, [], True, False),
            (404, 200, [new, new], True, False),
            (404, 200, [None], True, False),
            (404, 200, {}, False, False),
        ]:
            with (
                self.subTest(lookup=lookup, search=search, restarted=restarted),
                redirect_stdout(StringIO()) as log,
            ):
                proof = Proof.__new__(Proof)
                proof.install = Mock()
                proof.checks = []
                proof.install.request.side_effect = [(lookup, old), (search, rows)]
                proof.conversation = Mock(return_value={"status": 404})
                proof.target_thread_fingerprint = Mock(
                    return_value={
                        key: {"rows": 0} for key in ("thread", "checkpoints", "blobs", "writes")
                    }
                )
                proof.check_excluded_thread(
                    "candidate-restart" if restarted else "upgrade",
                    old["thread_id"],
                    "private-token",
                    new_thread=new["thread_id"] if restarted else None,
                )
                direct, listed = proof.install.request.call_args_list
                self.assertEqual(direct.args, ("GET", "/threads/private-old"))
                self.assertEqual(listed.args[:2], ("POST", "/threads/search"))
                for request in (direct, listed):
                    self.assertEqual(request.kwargs["token"], "private-token")
                self.assertEqual(all(check["passed"] for check in proof.checks), expected)
                self.assertNotIn("private-", str(proof.checks) + log.getvalue())

    def test_decline_requires_authenticated_absence_and_all_four_tables(self):
        for status, missing, count, expected in [
            (404, False, 0, True),
            (403, False, 0, False),
            (200, False, 0, False),
            (404, True, 0, False),
            (404, False, 1, False),
            (404, False, False, False),
        ]:
            with (
                self.subTest(status=status, missing=missing, count=count),
                redirect_stdout(StringIO()),
            ):
                proof = Proof.__new__(Proof)
                proof.install = Mock()
                proof.install.request.side_effect = [(404, {}), (200, [])]
                proof.checks = []
                proof.conversation = Mock(return_value={"status": status})
                tables = {key: {"rows": 0} for key in ("thread", "checkpoints", "blobs", "writes")}
                tables["writes"]["rows"] = count
                if missing:
                    del tables["blobs"]
                proof.target_thread_fingerprint = Mock(return_value=tables)
                proof.check_excluded_thread("upgrade", "old", "stub")
                proof.target_thread_fingerprint.assert_called_once_with(
                    proof.install, "upgrade", thread="old"
                )
                self.assertEqual(all(c["passed"] for c in proof.checks), expected)
                with self.assertRaises(RuntimeError):
                    proof.check_excluded_thread("upgrade", "old", "")

    def test_restart_requires_both_generations_and_different_start(self):
        from tempfile import TemporaryDirectory

        from scripts.qualification.v222_upgrade_rollback import CANDIDATE_QUESTION

        for problem in (
            "none",
            "same-start",
            "missing-old",
            "changed-checkpoint",
            "changed-source",
        ):
            with (
                self.subTest(problem=problem),
                TemporaryDirectory() as root,
                redirect_stdout(StringIO()),
            ):
                proof = Proof.__new__(Proof)
                proof.checks = []
                proof.project = "test"
                proof.args = Mock(start_fresh=False)
                proof.candidate_thread = "new"
                proof.candidate_conversation = {
                    "status": 200,
                    "messages": [["ai", "second"]],
                    "checkpoint_id": "v3",
                }
                original = {"status": 200, "messages": [["ai", "first"]]}
                before = {"env": {}, "workspace": {}, "threads": {"old": original}}
                install = proof.install = Mock(
                    home=Path(root),
                    env={
                        "DECEPTICON_QUANTUM_API_TOKEN": "stub",
                        "DECEPTICON_COMPOSE_PROJECT": "test",
                        "DECEPTICON_STACK_NAME": "test",
                    },
                )
                first = "test langgraph true 2026-12-31T00:01:00Z"
                second = first if problem == "same-start" else first.replace("01:", "02:")
                install.run.side_effect = [(0, first), (0, ""), (0, second)]
                proof.args = Mock(start_fresh=False, dataset="conversation")
                install.request.side_effect = [
                    *session_responses("old", QUESTION),
                    *session_responses("new", CANDIDATE_QUESTION),
                ]
                install.serve.return_value = (0, "")
                proof.source_sha256 = {"before": {"file": "same"}}
                proof.source_hashes = Mock(
                    return_value={"file": "other" if problem == "changed-source" else "same"}
                )
                proof.conversation = Mock(
                    side_effect=[
                        {"status": 404} if problem == "missing-old" else original,
                        dict(
                            proof.candidate_conversation,
                            checkpoint_id="different" if problem == "changed-checkpoint" else "v3",
                        ),
                    ]
                )
                if problem == "same-start":
                    with self.assertRaises(RuntimeError):
                        proof.restart_candidate(before)
                else:
                    proof.restart_candidate(before)
                self.assertEqual(all(c["passed"] for c in proof.checks), problem == "none")
                install.serve.assert_called_once_with("candidate-restart")


class RollbackReadbackTests(unittest.TestCase):
    def test_replay_requires_fresh_server_and_exact_unapproved_checkpoint(self):
        from copy import deepcopy

        from scripts.qualification.v222_upgrade_rollback import ANSWER, CANDIDATE_QUESTION, QUESTION

        messages = [
            {"type": "human", "content": CANDIDATE_QUESTION},
            {"type": "ai", "content": ANSWER},
        ]
        candidate = {
            "values": {"messages": messages, "private-key": "private-value"},
            "next": [],
            "tasks": [],
        }
        saved = {
            "values": {"messages": messages, "authorization_confirmed": False},
            "checkpoint": {"thread_id": "candidate", "checkpoint_id": "checkpoint"},
            "next": [],
            "tasks": [],
        }
        project = "dcrollback123456b"
        for case in (
            "ok",
            "stale",
            "other-project",
            "partial",
            "missing",
            "approved",
            "integer",
            "input-approval",
            "pending",
            "wrong-thread",
            "no-id",
            "different-id",
            "message",
            "values",
            "restart-failed",
            "missing-answer",
        ):
            with self.subTest(case=case), redirect_stdout(StringIO()):
                proof = Proof.__new__(Proof)
                proof.args = Mock(workspace="unscoped")
                proof.checks = []
                proof.diagnostics = []
                proof.candidate_thread = "candidate"
                proof.candidate_state = deepcopy(candidate)
                proof.restored_project = project
                install = proof.restored = Mock()
                install.env = {
                    "DECEPTICON_COMPOSE_PROJECT": project,
                    "DECEPTICON_STACK_NAME": project,
                }
                old = f"{project} langgraph true 2026-12-31T01:00:00.000000000Z"
                new = old.replace("01:00", "02:00")
                if case == "other-project":
                    old = old.replace(project, "unknown")
                install.run.side_effect = [(0, old), (0, ""), (0, old if case == "stale" else new)]
                install.serve.return_value = (1 if case == "restart-failed" else 0, "")
                after = deepcopy(saved)
                if case == "missing":
                    del after["values"]["authorization_confirmed"]
                if case == "approved":
                    after["values"]["authorization_confirmed"] = True
                if case == "integer":
                    after["values"]["authorization_confirmed"] = 0
                if case == "input-approval":
                    proof.candidate_state["values"]["authorization_confirmed"] = True
                if case == "pending":
                    after["tasks"] = [{"name": "private-value"}]
                if case == "wrong-thread":
                    after["checkpoint"]["thread_id"] = "other"
                if case == "no-id":
                    del after["checkpoint"]["checkpoint_id"]
                if case == "different-id":
                    after["checkpoint"]["checkpoint_id"] = "another"
                if case == "message":
                    after["values"]["messages"][1]["content"] = "changed"
                if case == "values":
                    after["values"]["other"] = "private-value"
                continued = deepcopy(saved)
                if case != "missing-answer":
                    continued["values"]["messages"].extend(
                        [{"type": "human", "content": QUESTION}, {"type": "ai", "content": ANSWER}]
                    )
                install.request.side_effect = [
                    (201 if case == "partial" else 200, {}),
                    (200, saved),
                    (200, after),
                    (200, [{"assistant_id": "agent", "graph_id": "decepticon"}]),
                    (200, {}),
                    (200, continued),
                ]
                proof.probe_reverse_state(install)
                self.assertTrue(proof.checks)
                self.assertEqual(all(c["passed"] for c in proof.checks), case == "ok")
                self.assertEqual(
                    any(c.args[1].endswith("/runs/wait") for c in install.request.call_args_list),
                    case in {"ok", "missing-answer"},
                )
                if case == "input-approval":
                    install.request.assert_not_called()
                self.assertNotIn("private-", str(proof.diagnostics) + str(proof.checks))

    def test_assistant_inventory_is_keyed_and_bounded(self):
        from scripts.qualification.v222_upgrade_rollback import assistant_inventory

        a = {"assistant_id": "private-id", "version": 1, "description": "secret"}
        b = {"assistant_id": "other", "version": 1}
        current = dict(a, version=2, description="changed")
        self.assertEqual(
            assistant_inventory([a, b], [b, current]),
            {
                "available": True,
                "matched": 2,
                "missing": 0,
                "additional": 0,
                "advanced": 1,
                "description_changed": 1,
                "both": 1,
            },
        )
        for bad in (None, [], [a, a], [dict(a, version=True)], [a] * 100):
            self.assertEqual(assistant_inventory([a], bad), {"available": False})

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
                    (200, {}),
                    (200, {"messages": expected}),
                    *session_responses("original", QUESTION),
                    (200, {"values": {"messages": messages}}),
                ]
                if messages == expected:
                    self.assertIn("original", proof.seed()["threads"])
                    calls = proof.install.request.call_args_list
                    self.assertEqual(calls[1].args, ("POST", "/threads", {}))
                    self.assertEqual(
                        calls[2].args,
                        ("PATCH", "/threads/original", {"metadata": session_metadata(QUESTION)}),
                    )
                else:
                    with self.assertRaisesRegex(RuntimeError, "exact seeded conversation"):
                        proof.seed()

    def test_combined_import_requires_exact_collision_and_stdin_only(self):
        proof = Proof.__new__(Proof)
        proof.project = "test"
        proof.candidate_thread = "00000000-0000-4000-8000-000000000001"
        proof.rollback_thread = "00000000-0000-4000-8000-000000000002"
        container = "a" * 64
        payload = b"7b7d"
        for envelope, write, replay, error, expected in [
            (payload, 0, 3, b"ERROR:  candidate thread collision\nCONTEXT: test", payload),
            (payload, 0, 3, b"ERROR:  unexpected destination", None),
            (payload, 0, 0, b"", None),
            (payload, 3, 3, b"ERROR:  candidate thread collision", None),
            (b"abc", 0, 3, b"", None),
            (b"aa\n\\.\nCOMMIT;", 0, 3, b"", None),
        ]:
            with self.subTest(envelope=envelope, write=write, replay=replay, error=error):
                proof.checks = []
                docker = Mock(
                    side_effect=[
                        Mock(returncode=0, stdout=envelope + b"\n", stderr=b""),
                        Mock(returncode=write, stderr=b""),
                        Mock(returncode=replay, stderr=error),
                    ]
                )
                with redirect_stdout(StringIO()) as output:
                    self.assertEqual(proof.combine_chat(docker, container), expected)
                self.assertNotIn(payload.decode(), output.getvalue() + str(proof.checks))
                source, *writes = docker.call_args_list
                self.assertIn("decepticon-test-postgres", source.args)
                self.assertTrue(source.kwargs["data"].startswith(b"BEGIN READ ONLY;"))
                self.assertEqual(len(writes), 0 if envelope != payload else 1 if write else 2)
                for call in writes:
                    self.assertIn(container, call.args)
                    self.assertEqual(call.args[-1], "rollback_copy")
                    self.assertNotIn(payload.decode(), str(call.args))
                    sql = call.kwargs["data"]
                    self.assertEqual(sql, writes[0].kwargs["data"])
                    self.assertIn(payload, sql)
                    self.assertIn(proof.candidate_thread.encode(), sql)
                    self.assertTrue(sql.strip().endswith(b"COMMIT;"))
        proof.rollback_thread = proof.candidate_thread
        docker = Mock()
        with redirect_stdout(StringIO()):
            self.assertIsNone(proof.combine_chat(docker, container))
        docker.assert_not_called()

    def test_recovery_import_requires_two_receipts_and_own_database(self):
        import json
        from unittest.mock import patch

        from scripts.qualification.v222_upgrade_rollback import (
            ANSWER,
            ROLLBACK_QUESTION,
            SOURCE_FILES,
        )

        cid = "b" * 64
        proof = Proof.__new__(Proof)
        proof.args = Mock(tag="test", workspace="legacy")
        proof.project = "dcrollback123"
        proof.restored_project = proof.project + "b"
        proof.install = Mock()
        proof.install.process_env.return_value = {}
        proof.source_sha256 = {"before": dict.fromkeys(SOURCE_FILES, "a" * 64)}
        proof.candidate_image_ids = {
            "ghcr.io/bittersecurity/decepticon-quantum-agent:test": "candidate"
        }
        proof.rollback_thread = "33333333-3333-4333-8333-333333333333"
        proof.rollback_conversation = {
            "status": 200,
            "messages": [["human", ROLLBACK_QUESTION], ["ai", ANSWER]],
        }
        receipt = b"migration receipt verified; live assistant and cron state authenticated\n"
        migration = (
            receipt
            + b"migrated database rollback_copy\nmigrated-readable 2\nempty-written 0\nunsupported 0\nSOURCE not modified\ndefault Compose not switched\nresume uses Quantum POST /threads/{thread_id}/runs\n"
        )
        for case in ("ok", "bad-id", "start", "migrate", "verify", "order", "cleanup"):
            with self.subTest(case=case), redirect_stdout(StringIO()):
                proof.checks = []

                def invoke(args, **kwargs):
                    op = args[1]
                    self.assertNotIn(kwargs["env"]["POSTGRES_PASSWORD"], str(args))
                    self.assertNotIn("decepticon_quantum", str(args))
                    output = b""
                    code = 0
                    if op == "create":
                        self.assertIn("none", args)
                        output = b"unknown" if case == "bad-id" else cid.encode()
                    elif op == "run":
                        self.assertIn("container:" + cid, args)
                        self.assertEqual(sum(a.endswith(",readonly") for a in args), 2)
                        self.assertIn("--tmpfs", args)
                        manifest = kwargs["input"].decode()
                        self.assertIn("a" * 64 + "  /stage/.langgraph_retry_counter.pckl", manifest)
                        self.assertIn("c" * 64 + "  /stage/.langgraph_ops.pckl", manifest)
                        self.assertEqual(len(manifest.splitlines()), 21)
                        if "default_transaction_read_only" in str(args):
                            output = receipt if case != "verify" else b""
                        else:
                            output = migration
                            code = int(case == "migrate")
                    else:
                        self.assertIn(cid, args)
                        if op == "start" and case == "start":
                            code = 1
                        if op == "rm" and case == "cleanup":
                            code = 1
                        if "psql" in args:
                            messages = [
                                {"type": "human", "content": ROLLBACK_QUESTION},
                                {"type": "ai", "content": ANSWER},
                            ]
                            output = json.dumps(
                                messages[::-1] if case == "order" else messages
                            ).encode()
                    return Mock(returncode=code, stdout=output, stderr=b"private" if code else b"")

                with patch("subprocess.run", side_effect=invoke) as run:
                    proof.rehearse_rollback_import(dict.fromkeys(SOURCE_FILES, "c" * 64))
                self.assertEqual(all(c["passed"] for c in proof.checks), case == "ok")
                self.assertNotIn("private", str(proof.checks))
                if case == "bad-id":
                    self.assertEqual(run.call_count, 1)
                else:
                    self.assertEqual(run.call_args.args[0], ["docker", "rm", "--volumes", cid])

    def test_retained_checkpoint_uses_only_stdin_and_exact_receipt(self):
        import json
        from unittest.mock import patch

        proof = Proof.__new__(Proof)
        proof.install = Mock(root=Path("."))
        proof.install.process_env.return_value = {}
        proof.install.env = {"POSTGRES_PASSWORD": "test-password"}
        proof.project = "dcrollback123456"
        proof.args = Mock(tag="dev")
        proof.candidate_thread = "synthetic-thread"
        proof.candidate_state = {
            "checkpoint": {
                "thread_id": proof.candidate_thread,
                "checkpoint_id": "synthetic-id",
                "checkpoint_ns": "",
            },
            "values": {
                "messages": [{"type": "ai", "content": "private-message"}],
                "skills_metadata": [{"name": "private-skill"}],
                "other": "excluded",
            },
        }
        expected = b"retained root checkpoint matches candidate messages and skill metadata\n"
        for code, out, err, verdict in (
            (0, expected, b"", "retained chat verified"),
            (0, expected + b"other", b"", "retained chat verification failed"),
            (0, expected, b"warning", "retained chat verification failed"),
            (1, expected, b"private-message", "retained chat verification failed"),
            (
                1,
                b"",
                b"python_checkpoint_migrate: retained skill metadata differs",
                "retained skill metadata differs",
            ),
        ):
            with self.subTest(code=code, verdict=verdict), patch("subprocess.run") as run:
                run.return_value = Mock(returncode=code, stdout=out, stderr=err)
                self.assertEqual(proof.run_reentry_plan(retained=True), verdict)
                args = run.call_args.args[0]
                self.assertIn("--interactive", args)
                self.assertNotIn("--mount", args)
                self.assertIn("default_transaction_read_only%3Don", args[-1])
                for marker in ("private-", "synthetic-", "test-password", "JOURNAL_KEY"):
                    self.assertNotIn(marker, str(args))
                payload = json.loads(run.call_args.kwargs["input"])
                self.assertEqual(
                    set(payload), {"thread_id", "checkpoint_id", "messages", "skills_metadata"}
                )
                self.assertEqual(
                    payload["skills_metadata"], proof.candidate_state["values"]["skills_metadata"]
                )
        proof.candidate_state["checkpoint"]["thread_id"] = "other"
        with patch("subprocess.run") as run:
            self.assertEqual(
                proof.run_reentry_plan(retained=True), "missing candidate checkpoint reference"
            )
            run.assert_not_called()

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
        complete = b"preserve 11 re-registered system version(s) separately\n" + expected
        separate = (
            b"keep 18 target description version(s) separately; no shared current selection\n"
            + complete
        )
        for workspace, output, error, passed in (
            ("unscoped", separate, b"", True),
            ("unscoped", complete, b"", False),
            ("unscoped", separate.replace(b"18 target", b"17 target"), b"", False),
            ("unscoped", separate, b"warning", False),
            ("legacy", separate, b"", False),
            ("unknown", complete, b"", False),
        ):
            proof.args.workspace = workspace
            with self.subTest(workspace=workspace, passed=passed), patch("subprocess.run") as run:
                run.return_value = Mock(returncode=0, stdout=output, stderr=error)
                self.assertEqual(
                    proof.run_reentry_plan() == "registration history identified", passed
                )
        proof.args.workspace = "legacy"
        temporary = b"temporary copy passed preflight with 1 baseline counter(s); no source or target writes\n"
        recovered = temporary + b"SOURCE is decodable and eligible; target was not contacted\n"
        for code, output, error, passed in (
            (0, temporary, b"", False),
            (0, recovered, b"", True),
            (1, recovered, b"synthetic-private-value", False),
            (0, recovered, b"unexpected", False),
            (0, recovered.replace(b"1 baseline", b"2 baseline"), b"", False),
            (0, complete, b"", False),
        ):
            with self.subTest(code=code, passed=passed), patch("subprocess.run") as run:
                run.return_value = Mock(returncode=code, stdout=output, stderr=error)
                result = proof.run_reentry_plan(recovery=True)
                self.assertEqual(result == "temporary counter recovery verified", passed)
                self.assertNotIn("synthetic-private-value", result)
                args = run.call_args.args[0]
                self.assertNotIn("synthetic-private-value", str(args))
                self.assertIn("check-retry-recovery /baseline /source", args[-1])
                self.assertIn("stage-retry-recovery /baseline /source", args[-1])
                self.assertIn('preflight "/output/$copy"', args[-1])
                self.assertIn("/output:rw,noexec,nosuid,nodev,mode=0700", args)
                self.assertIn("default_transaction_read_only%3Don", args[-1])
                self.assertEqual(sum(item.endswith(",readonly") for item in args), 2)
        collision = "new SOURCE thread collides with target data"
        prefix = b"python_checkpoint_migrate: SOURCE changed outside independent threads: "
        summary = b"assistants=2/2/1[updated_at,versions] items=0/0/0[] crons=0/0/0[]"
        target = b"target assistants=21/21/1[history_length,recursion_limit,updated_at,version,versions] versions added=1 missing=0 modified=0; preserve both histories and review changes before re-entry"
        helper = b"python_checkpoint_migrate: "
        for code, output, error, verdict in (
            (1, b"", helper + target, target.decode()),
            (
                1,
                b"",
                helper + target.replace(b"added=1", b"added=12345678901"),
                "invalid target diagnostic",
            ),
            (
                1,
                b"",
                helper + target.replace(b"recursion_limit", b"private"),
                "invalid target diagnostic",
            ),
            (
                1,
                b"",
                helper + b"cannot read target assistant versions",
                "cannot read target assistant versions",
            ),
            (1, b"", prefix + summary + b"\n", summary.decode()),
            (
                1,
                b"",
                prefix + summary.replace(b"versions", b"secret"),
                "invalid collection diagnostic",
            ),
            (0, complete, b"", "registration history identified"),
            (0, complete.replace(b"11 re-", b"10 re-"), b"", "unexpected plan"),
            (0, expected, b"", "unexpected plan"),
            (0, complete.replace(b"1 independent", b"2 independent"), b"", "unexpected plan"),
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

    def test_post_rollback_catalog_binds_current_hashes_without_replacing_seed(self):
        import json
        from unittest.mock import patch

        from scripts.qualification.v222_upgrade_rollback import SOURCE_FILES

        proof = Proof.__new__(Proof)
        proof.checks = []
        proof.diagnostics = []
        proof.args = Mock(tag="3.0.0-dev")
        proof.project = "dcrollback123456"
        proof.run_catalog_summary = {"run_count": 1}
        hashes = dict.fromkeys(SOURCE_FILES, "f" * 64)
        catalog = {
            "format": "decepticon-v2.2.2-run-inventory-v1",
            "source_files": [{"name": key, "sha256": value} for key, value in hashes.items()],
            "counter_rows": [{"present_in_runs": False}],
            "run_rows": [],
            "non_json_shapes": ["secret"],
        }
        with patch("subprocess.run") as run, redirect_stdout(StringIO()):
            run.return_value = Mock(returncode=0, stdout=json.dumps(catalog))
            proof.catalog_source_runs("reentry-plan", hashes)
            self.assertTrue(all(c["passed"] for c in proof.checks))
            self.assertEqual(proof.diagnostics[0]["orphan_retry_counter_count"], 1)
            self.assertNotIn("secret", repr(proof.diagnostics))
            self.assertEqual(proof.run_catalog_summary, {"run_count": 1})
            proof.catalog_source_runs("reentry-plan", {})
            self.assertFalse(proof.checks[-1]["passed"])
            self.assertEqual(len(proof.diagnostics), 1)

    def test_decoder_diagnostic_only_names_a_known_source_file(self):
        self.assertEqual(
            Proof.planner_failure(
                b"python_checkpoint_migrate: decode failed: /private/.langgraph_ops.pckl: mutable pickle alias changed after reference",
                1,
            ),
            "planner refused: mutable pickle alias changed after reference (.langgraph_ops.pckl)",
        )
