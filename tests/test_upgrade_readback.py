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


class ForwardRollbackTests(unittest.TestCase):
    def test_controlled_failure_and_interruption_restore_before_candidate_start(self):
        from tempfile import TemporaryDirectory

        from scripts.qualification.v222_upgrade_rollback import UPGRADED_FILES

        for mode, code, output, passes in (
            ("interrupt", 0, "migration complete", True),
            ("interrupt", 1, "unexpected migration failure", False),
            ("target-conflict", 1, "existing Quantum target cannot be verified", True),
            ("target-conflict", 0, "unexpected migration success", False),
        ):
            with (
                self.subTest(mode=mode, code=code),
                TemporaryDirectory() as root,
                redirect_stdout(StringIO()),
            ):
                home = Path(root) / "home"
                home.mkdir()
                for name in UPGRADED_FILES:
                    path = home / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text("old release\n")
                launcher = Path(root) / "decepticon"
                launcher.write_bytes(b"old launcher")
                proof = Proof.__new__(Proof)
                proof.args = Mock(
                    start_fresh=False,
                    interrupt_after_migrate=mode == "interrupt",
                    fail_with_existing_target=mode == "target-conflict",
                )
                proof.install = Mock(home=home, launcher=launcher)
                proof.install.answer_prompt.return_value = (code, output)
                proof.install_candidate_files = Mock()
                proof.seed_unverified_target = Mock()
                proof.source_hashes = Mock(return_value={"source": "unchanged"})
                proof.source_sha256 = {"before": {"source": "unchanged"}}
                proof.rollback_after_interrupted_upgrade = Mock()
                proof.start_candidate = Mock()
                proof.project = "dcrollback1234567890abcdef"
                proof.report_dir = Path(root) / "report"
                proof.checks = []
                before = {"threads": {"thread": {"status": 200}}}

                proof.upgrade(before)

                self.assertEqual(proof.outcome()[0] == "passed", passes)
                proof.rollback_after_interrupted_upgrade.assert_called_once_with(before)
                proof.start_candidate.assert_not_called()
                self.assertEqual(
                    proof.seed_unverified_target.call_count, int(mode == "target-conflict")
                )

    def test_restored_v2_api_must_reopen_the_exact_checkpoint_after_restart(self):
        from shutil import rmtree
        from tempfile import TemporaryDirectory
        from unittest.mock import patch

        from scripts.qualification.v222_upgrade_rollback import ANSWER

        for changed in (False, True):
            with (
                self.subTest(changed=changed),
                TemporaryDirectory(prefix="decepticon-rollback-", dir="/tmp") as root,
                redirect_stdout(StringIO()),
            ):
                source = Path(root)
                restored_root = source.with_name(source.name + "b")
                self.addCleanup(rmtree, restored_root, ignore_errors=True)
                report = source / "report"
                (report / "old-files").mkdir(parents=True)
                (report / "old-files/decepticon").write_bytes(b"published-v2-binary")
                old_home = source / "user/.decepticon"
                restored_home = restored_root / "user/.decepticon"
                restored_launcher = restored_root / "user/.local/bin/decepticon"
                old = Mock(root=source, home=old_home)
                old.stop.return_value = 0
                restored = Mock(
                    root=restored_root,
                    home=restored_home,
                    launcher=restored_launcher,
                    env={"OPERATOR": "keep", "DECEPTICON_HOME": str(restored_home)},
                )
                restored.serve.return_value = (0, "")
                restored.stop.return_value = 0
                thread = "old-thread"
                state = {
                    "values": {
                        "messages": [
                            {"type": "human", "content": QUESTION},
                            {"type": "ai", "content": ANSWER},
                        ]
                    },
                    "checkpoint": {"checkpoint_id": "original-checkpoint"},
                }
                second = dict(state, checkpoint={"checkpoint_id": "changed"}) if changed else state
                restored.request.side_effect = [
                    *session_responses(thread, QUESTION),
                    (200, state),
                    *session_responses(thread, QUESTION),
                    (200, second),
                ]

                def restore_snapshot(*_args, **_kwargs):
                    restored_launcher.parent.mkdir(parents=True)
                    restored_launcher.write_bytes(b"published-v2-binary")
                    workspace = restored_home / "workspace"
                    workspace.mkdir(parents=True)
                    (workspace / "operator-note.md").write_bytes(b"keep")
                    return 0, "snapshot restored"

                old.run.side_effect = restore_snapshot
                proof = Proof.__new__(Proof)
                proof.install = old
                proof.project = "dcrollback1234567890abcdef"
                proof.project_resources = Mock(
                    return_value={"containers": [], "volumes": [], "networks": []}
                )
                proof.prepared = {proof.project: old}
                proof.args = Mock(port_base=31000, dataset="conversation")
                proof.report_dir = report
                proof.source_sha256 = {"before": {"source": "original-hash"}}
                proof.source_hashes = Mock(return_value={"source": "original-hash"})
                proof.checks = []
                saved = {
                    "status": 200,
                    "checkpoint_id": "original-checkpoint",
                    "messages": [["human", QUESTION], ["ai", ANSWER]],
                }
                before = {
                    "env": {"OPERATOR": "keep", "DECEPTICON_HOME": str(old_home)},
                    "workspace": {"operator-note.md": b"keep"},
                    "threads": {thread: saved},
                }
                with patch(
                    "scripts.qualification.v222_upgrade_rollback.Install", return_value=restored
                ):
                    if changed:
                        with self.assertRaises(RuntimeError):
                            proof.rollback_after_interrupted_upgrade(before)
                    else:
                        proof.rollback_after_interrupted_upgrade(before)
                self.assertEqual(proof.outcome()[0], "failed" if changed else "passed")
                self.assertEqual(restored.serve.call_count, 2)


class LegacyDecisionTests(unittest.TestCase):
    def test_restore_failure_wrapper_only_blocks_disposable_second_volume(self):
        import subprocess
        from tempfile import TemporaryDirectory

        from scripts.qualification.v222_upgrade_rollback import write_restore_failure_docker

        with TemporaryDirectory() as root:
            root = Path(root)
            fake_docker = root / "real-docker"
            fake_docker.write_text("#!/bin/sh\nprintf '%s\\n' \"$@\"\n")
            fake_docker.chmod(0o700)
            wrapper = root / "docker"
            blocked = "dcrollback0123456789abcdefi_postgres_data"
            write_restore_failure_docker(wrapper, str(fake_docker), blocked)
            allowed = subprocess.run(
                [str(wrapper), "volume", "create", "dcrollback0123456789abcdefi_langgraph_data"],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(allowed.returncode, 0)
            self.assertIn("langgraph_data", allowed.stdout)
            denied = subprocess.run(
                [str(wrapper), "volume", "create", blocked],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(denied.returncode, 42)
            self.assertEqual(denied.stdout, "")
            with self.assertRaises(ValueError):
                write_restore_failure_docker(wrapper, str(fake_docker), "user_volume")

    def test_main_run_catalog_without_optional_shapes_is_accepted(self):
        import json
        from unittest.mock import patch

        from scripts.qualification.v222_upgrade_rollback import SOURCE_FILES

        with redirect_stdout(StringIO()):
            proof = Proof.__new__(Proof)
            proof.args = Mock(tag="candidate")
            proof.project = "dcrollback0123456789abcdef"
            proof.checks = []
            proof.run_catalog_summary = {}
            hashes = {name: "a" * 64 for name in SOURCE_FILES}
            payload = {
                "format": "decepticon-v2.2.2-run-inventory-v1",
                "source_files": [
                    {"name": name, "sha256": digest} for name, digest in hashes.items()
                ],
                "run_rows": [{"status": "success"}],
                "counter_rows": [{"present_in_runs": True}],
            }
            with patch(
                "subprocess.run", return_value=Mock(returncode=0, stdout=json.dumps(payload))
            ):
                proof.catalog_source_runs("seed", hashes)
            self.assertEqual(proof.outcome(), ("passed", 0))
            self.assertEqual(proof.run_catalog_summary["non_json_shapes"], [])

    def test_preflight_failure_classification_keeps_private_output_out(self):
        result = Proof.planner_failure(
            b"python_checkpoint_migrate: terminal run private-path private-value", 1
        )
        self.assertEqual(result, "helper refused: terminal run")
        self.assertNotIn("private", result)

    def test_reviewed_disposable_scope_can_start_after_measured_refusal(self):
        import hashlib
        import json
        from tempfile import TemporaryDirectory

        from scripts.qualification.v222_upgrade_rollback import ENGAGEMENT, LEGACY_ROE

        with TemporaryDirectory(prefix="decepticon-rollback-") as root, redirect_stdout(StringIO()):
            proof = Proof.__new__(Proof)
            proof.args = Mock(workspace="legacy")
            proof.checks = []
            proof.project = "isolated"
            proof.source_sha256 = {"before": {"file": "saved"}}
            proof.source_hashes = Mock(return_value={"file": "saved"})
            home = Path(root) / "user" / ".decepticon"
            roe = home / "workspace" / ENGAGEMENT / "plan" / "roe.json"
            roe.parent.mkdir(parents=True)
            roe.write_text(json.dumps(LEGACY_ROE, indent=2) + "\n")
            digest = hashlib.sha256(roe.read_bytes()).hexdigest()
            install = proof.install = Mock(root=Path(root), home=home, launcher=Path(root) / "bin")
            install.serve.return_value = (
                1,
                "existing workspace scope needs explicit operator approval",
            )
            install.run.return_value = (0, "")

            def approve(*_args, **_kwargs):
                trusted = home / "trusted" / ENGAGEMENT / "roe.json"
                trusted.parent.mkdir(parents=True)
                trusted.write_bytes(roe.read_bytes())
                return 0, f"Trust this existing workspace scope? {digest} Trust these bytes"

            install.answer_prompt.side_effect = approve
            self.assertTrue(proof.start_candidate())
            self.assertEqual(proof.outcome(), ("passed", 0))
            self.assertEqual(install.answer_prompt.call_args.kwargs["marker"], b"Trust these bytes")
            self.assertIn(
                "label=com.docker.compose.project=isolated", install.run.call_args.args[1]
            )

    def test_changed_or_non_disposable_scope_is_never_approved(self):
        import json
        from tempfile import TemporaryDirectory

        from scripts.qualification.v222_upgrade_rollback import ENGAGEMENT, LEGACY_ROE

        for case in ("changed", "symlink", "not-disposable"):
            with (
                self.subTest(case=case),
                TemporaryDirectory(prefix="decepticon-rollback-") as root,
                redirect_stdout(StringIO()),
            ):
                proof = Proof.__new__(Proof)
                proof.checks = []
                home = Path(root) / "user" / ".decepticon"
                roe = home / "workspace" / ENGAGEMENT / "plan" / "roe.json"
                roe.parent.mkdir(parents=True)
                roe.write_text(json.dumps(LEGACY_ROE, indent=2) + "\n")
                if case == "changed":
                    roe.write_text('{"in_scope": ["example.com"]}\n')
                if case == "symlink":
                    roe.rename(roe.with_suffix(".saved"))
                    roe.symlink_to(roe.with_suffix(".saved"))
                install = proof.install = Mock(
                    root=Path("/workspace") if case == "not-disposable" else Path(root), home=home
                )
                with self.assertRaises(RuntimeError):
                    proof.review_disposable_legacy_scope()
                install.answer_prompt.assert_not_called()
                self.assertEqual(proof.outcome(), ("failed", 1))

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
