"""bash_output / bash_kill / bash_status tool unit tests."""

import asyncio
import importlib
from pathlib import Path
from unittest.mock import AsyncMock, MagicMock

import pytest
from decepticon_sandbox.kernel import BackgroundJobTracker
from decepticon_sandbox.kernel.protocol import FileUploadResponse

from decepticon.tools.bash.bash import (
    bash,
    bash_kill,
    bash_output,
    bash_status,
    bash_workspace,
    set_sandbox,
)


def test_runtime_config_is_not_part_of_model_tool_schemas():
    for tool in (bash, bash_output, bash_kill, bash_status):
        assert "config" not in tool.tool_call_schema.model_json_schema()["properties"]


def _fake_sandbox():
    sandbox = MagicMock()
    sandbox._jobs = BackgroundJobTracker()
    return sandbox


def test_bash_output_running_job_returns_running_marker():
    sandbox = _fake_sandbox()
    sandbox._jobs.register("scan", command="nmap", initial_markers=1)
    sandbox.poll_completion = MagicMock(side_effect=lambda s: sandbox._jobs.get(s))
    sandbox.read_session_log_diff = MagicMock(return_value="partial output")
    set_sandbox(sandbox)

    result = asyncio.run(bash_output.ainvoke({"session": "scan"}))

    assert "[RUNNING" in result
    assert "partial output" in result


def test_bash_output_done_job_marks_consumed_and_exposes_exit_code():
    sandbox = _fake_sandbox()
    sandbox._jobs.register("scan", command="nmap", initial_markers=1)
    sandbox._jobs.mark_complete("scan", exit_code=0)
    sandbox.poll_completion = MagicMock(side_effect=lambda s: sandbox._jobs.get(s))
    sandbox.read_session_log_diff = MagicMock(return_value="full nmap output")
    set_sandbox(sandbox)

    result = asyncio.run(bash_output.ainvoke({"session": "scan"}))

    assert "[DONE" in result
    assert "exit=0" in result
    assert sandbox._jobs.get("scan").consumed is True


def test_bash_output_idle_when_no_job_registered():
    sandbox = _fake_sandbox()
    sandbox.poll_completion = MagicMock(return_value=None)
    sandbox.read_session_log_diff = MagicMock(return_value="")
    set_sandbox(sandbox)

    result = asyncio.run(bash_output.ainvoke({"session": "never-seen"}))

    assert "[IDLE]" in result


def test_bash_kill_invokes_sandbox_kill_session():
    sandbox = _fake_sandbox()
    sandbox._jobs.register("scan", command="nmap", initial_markers=1)
    sandbox.kill_session = MagicMock()
    set_sandbox(sandbox)

    result = asyncio.run(bash_kill.ainvoke({"session": "scan"}))

    sandbox.kill_session.assert_called_once_with("scan")
    assert "[KILLED]" in result
    assert "scan" in result


def test_bash_status_lists_running_and_done_jobs():
    sandbox = _fake_sandbox()
    sandbox._jobs.register("scan", command="nmap target", initial_markers=1)
    sandbox._jobs.register("brute", command="hydra ...", initial_markers=1)
    sandbox._jobs.mark_complete("brute", exit_code=1)
    sandbox.poll_completion = MagicMock(side_effect=lambda s: sandbox._jobs.get(s))
    set_sandbox(sandbox)

    result = asyncio.run(bash_status.ainvoke({}))

    assert "scan" in result and "running" in result
    assert "brute" in result and "exit=1" in result


def test_bash_status_empty_returns_empty_marker():
    sandbox = _fake_sandbox()
    set_sandbox(sandbox)
    with bash_workspace("/workspace/test"):
        result = asyncio.run(bash_status.ainvoke({}))
    assert "[EMPTY]" in result


def test_bash_background_uses_engagement_workspace_context():
    sandbox = _fake_sandbox()
    sandbox.execute = MagicMock()
    sandbox.start_background = MagicMock()
    set_sandbox(sandbox)

    with bash_workspace("/workspace/test"):
        result = asyncio.run(
            bash.ainvoke(
                {
                    "command": "sleep 1",
                    "background": True,
                    "session": "scan",
                    "description": "Sleep in the background",
                }
            )
        )

    sandbox.start_background.assert_called_once_with(
        command="sleep 1",
        session="scan",
        workspace_path="/workspace/test",
    )
    assert "[BACKGROUND]" in result


def test_bash_uses_engagement_workspace_from_environment(monkeypatch):
    sandbox = _fake_sandbox()
    sandbox.execute = MagicMock()
    sandbox.execute_tmux_async = AsyncMock(return_value="ok")
    set_sandbox(sandbox)
    monkeypatch.setenv("DECEPTICON_ENGAGEMENT", "env-engagement")

    result = asyncio.run(bash.ainvoke({"command": "pwd", "description": "Print working directory"}))

    sandbox.execute_tmux_async.assert_called_once_with(
        command="pwd",
        session="main",
        timeout=120,
        is_input=False,
        workspace_path="/workspace/env-engagement",
    )
    assert result == "ok"


def test_large_output_without_engagement_workspace_does_not_create_root_scratch():
    sandbox = _fake_sandbox()
    sandbox.execute = MagicMock()
    sandbox.execute_tmux_async = AsyncMock(return_value="x" * 15_001)
    sandbox.session_log_path = MagicMock(return_value="/workspace/.sessions/main.log")
    set_sandbox(sandbox)

    result = asyncio.run(
        bash.ainvoke(
            {"command": "big", "description": "Produce large output"},
            config={"configurable": {"workspace_path": "/workspace"}},
        )
    )

    assert "/workspace/.scratch" not in result
    assert "not written" in result
    assert "full log at /workspace/.sessions/main.log" in result
    sandbox.execute.assert_not_called()


def test_large_output_upload_error_returns_unsaved_output():
    output = "x" * 15_001
    sandbox = _fake_sandbox()
    sandbox.execute_tmux_async = AsyncMock(return_value=output)
    sandbox.upload_files = MagicMock(
        side_effect=lambda files: [FileUploadResponse(path=files[0][0], error="permission_denied")]
    )
    set_sandbox(sandbox)

    result = asyncio.run(
        bash.ainvoke(
            {"command": "big", "description": "Produce large output"},
            config={"configurable": {"workspace_path": "/workspace/test"}},
        )
    )

    assert result.startswith("[Output offload failed: permission_denied]")
    assert output in result
    assert "[Full output:" not in result


def _url_list(count):
    return "\n".join(f"https://app.example.com/page{i} [200]" for i in range(count))


def _run_bash(output):
    sandbox = _fake_sandbox()
    sandbox.execute_tmux_async = AsyncMock(return_value=output)
    sandbox.upload_files.side_effect = lambda files: [
        FileUploadResponse(path=path) for path, _ in files
    ]
    set_sandbox(sandbox)
    result = asyncio.run(
        bash.ainvoke(
            {"command": "httpx -l urls", "session": "scan", "description": "Probe URLs"},
            config={"configurable": {"workspace_path": "/workspace/engagement"}},
        )
    )
    return sandbox, result


def test_distinct_lines_with_a_shared_prefix_are_kept():
    output = _url_list(200)
    sandbox, result = _run_bash(output)

    assert result == output
    sandbox.upload_files.assert_not_called()


@pytest.mark.parametrize(
    ("output", "expected"),
    [
        ("same\n" * 13 + "end", "same\n" * 5 + "  [... 3 identical lines omitted ...]\n"),
        ("same\n" * 10 + "end", "same\n" * 10 + "end"),
        ("a" + "\n" * 40 + "b", "a" + "\n" * 40 + "b"),
    ],
)
def test_only_long_runs_of_identical_lines_are_collapsed(output, expected):
    _, result = _run_bash(output)

    assert result.startswith(expected)
    assert result.endswith(output[-5:])


def test_scratch_file_holds_every_output_line():
    output = "same line\n" * 30 + _url_list(600)
    sandbox, result = _run_bash(output)

    [(path, saved)] = sandbox.upload_files.call_args.args[0]
    assert saved.decode() == output
    assert f"[Full output: {path}" in result
    assert "[... 20 identical lines omitted ...]" in result


@pytest.mark.parametrize("log_path_fails", [False, True])
def test_long_session_diff_points_to_the_log_or_stays_whole(log_path_fails):
    output = _url_list(600)
    sandbox = _fake_sandbox()
    sandbox.poll_completion = MagicMock(return_value=None)
    sandbox.read_session_log_diff = MagicMock(return_value=output)
    sandbox.session_log_path = MagicMock(
        return_value="/workspace/.sessions/scan.log",
        side_effect=RuntimeError("unavailable") if log_path_fails else None,
    )
    set_sandbox(sandbox)

    result = asyncio.run(bash_output.ainvoke({"session": "scan"}))

    if log_path_fails:
        assert output in result
    else:
        assert "full log at /workspace/.sessions/scan.log" in result
        assert len(result) < 15_000


def test_large_outputs_from_same_command_keep_both_scratch_files(tmp_path, monkeypatch):
    sandbox = _fake_sandbox()
    first_output = "a" * 15_001
    second_output = "b" * 15_001
    sandbox.execute_tmux_async = AsyncMock(side_effect=[first_output, second_output])
    written_paths = []

    def upload_files(files):
        responses = []
        for path, content in files:
            written_paths.append(path)
            (tmp_path / Path(path).name).write_bytes(content)
            responses.append(FileUploadResponse(path=path))
        return responses

    sandbox.upload_files.side_effect = upload_files
    set_sandbox(sandbox)
    bash_module = importlib.import_module("decepticon.tools.bash.bash")
    monkeypatch.setattr(bash_module.time, "time", lambda: 1_000_000)

    async def run_twice():
        return [
            await bash.ainvoke(
                {"command": "cat big.txt", "session": "scan", "description": "Read large output"},
                config={"configurable": {"workspace_path": "/workspace/engagement"}},
            )
            for _ in range(2)
        ]

    results = asyncio.run(run_twice())

    assert len(set(written_paths)) == 2
    assert all(path.startswith("/workspace/engagement/.scratch/") for path in written_paths)
    assert all(path in result for path, result in zip(written_paths, results))
    assert (tmp_path / Path(written_paths[0]).name).read_bytes() == first_output.encode()
    assert (tmp_path / Path(written_paths[1]).name).read_bytes() == second_output.encode()
