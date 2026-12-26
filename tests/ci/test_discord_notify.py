"""Exercise Discord payload formatting and the notification workflows."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import yaml

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / ".github/scripts/discord_notify.py"
RELEASES = ROOT / ".github/workflows/discord-releases.yml"
CONTRIBUTE = ROOT / ".github/workflows/discord-contribute.yml"
VOUCH = ROOT / ".github/workflows/vouch-command.yml"
TRICKY_TITLE = 'Fix "quotes"\nand $(reboot) `id` \\ path'
TRICKY_NOTES = 'Notes with "quotes", a newline,\nand JSON {braces} plus emoji 🙂'
WEBHOOK = "https://discord.com/api/webhooks/1/test-token-not-real"


def run_notify(
    mode: str, extra_env: dict[str, str], dry_run: bool = True
) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env.update(extra_env)
    command = [sys.executable, str(SCRIPT)]
    if dry_run:
        command.append("--dry-run")
    command.append(mode)
    return subprocess.run(command, check=False, capture_output=True, text=True, env=env)


def load_workflow(path: Path) -> dict[Any, Any]:
    loaded = yaml.safe_load(path.read_text())
    assert isinstance(loaded, dict)
    return loaded


def run_blocks(workflow: dict[Any, Any]) -> list[str]:
    blocks: list[str] = []
    jobs = workflow.get("jobs", {})
    assert isinstance(jobs, dict)
    for job in jobs.values():
        assert isinstance(job, dict)
        for step in job.get("steps", []):
            run = step.get("run")
            if isinstance(run, str):
                blocks.append(run)
    return blocks


def test_unset_secret_skips_without_failing() -> None:
    result = run_notify("pr-merged", {"DISCORD_CONTRIBUTE_WEBHOOK": ""})
    assert result.returncode == 0
    assert "Discord webhook is unset" in result.stdout
    assert "DISCORD_CONTRIBUTE_WEBHOOK" not in result.stdout
    assert result.stderr == ""


def test_release_payload_survives_quotes_and_newlines() -> None:
    result = run_notify(
        "release",
        {
            "DISCORD_RELEASES_WEBHOOK": WEBHOOK,
            "EVENT_NAME": "release",
            "RELEASE_NAME": TRICKY_TITLE,
            "RELEASE_TAG": "v1.2.3",
            "RELEASE_URL": "https://github.com/BitterSecurity/Decepticon/releases/tag/v1.2.3",
            "RELEASE_AUTHOR": "releaser",
            "RELEASE_BODY": TRICKY_NOTES,
            "RELEASE_PRERELEASE": "false",
        },
    )
    assert result.returncode == 0, result.stderr
    payload = json.loads(result.stdout)
    embed = payload["embeds"][0]
    assert "quotes" in embed["title"]
    assert "\n" not in embed["description"]
    assert "JSON {braces}" in embed["description"]
    assert embed["fields"][0]["value"] == "v1.2.3"
    json.dumps(payload)


def test_pr_payload_survives_shell_metacharacters() -> None:
    result = run_notify(
        "pr-merged",
        {
            "DISCORD_CONTRIBUTE_WEBHOOK": WEBHOOK,
            "PR_NUMBER": "42",
            "PR_TITLE": TRICKY_TITLE,
            "PR_URL": "https://github.com/BitterSecurity/Decepticon/pull/42",
            "PR_AUTHOR": "fork-author",
            "PR_MERGED_BY": "maintainer",
            "REPOSITORY": "BitterSecurity/Decepticon",
        },
    )
    assert result.returncode == 0, result.stderr
    payload = json.loads(result.stdout)
    embed = payload["embeds"][0]
    assert "$(reboot)" in embed["title"]
    assert "`id`" in embed["description"]
    assert embed["fields"][0]["value"] == "fork-author"
    assert WEBHOOK not in result.stdout
    assert WEBHOOK not in result.stderr


def test_vouch_payload_uses_handle_from_env() -> None:
    result = run_notify(
        "vouch",
        {
            "DISCORD_CONTRIBUTE_WEBHOOK": WEBHOOK,
            "VOUCH_HANDLE": 'new"user',
            "VOUCH_BY": "maintainer",
            "VOUCH_DISCUSSION_URL": "https://github.com/BitterSecurity/Decepticon/discussions/9",
        },
    )
    assert result.returncode == 0, result.stderr
    payload = json.loads(result.stdout)
    assert payload["embeds"][0]["fields"][0]["value"] == 'new"user'


def test_long_release_notes_are_truncated() -> None:
    result = run_notify(
        "release",
        {
            "DISCORD_RELEASES_WEBHOOK": WEBHOOK,
            "EVENT_NAME": "release",
            "RELEASE_NAME": "Long notes",
            "RELEASE_TAG": "v9.9.9",
            "RELEASE_URL": "https://github.com/BitterSecurity/Decepticon/releases/tag/v9.9.9",
            "RELEASE_AUTHOR": "releaser",
            "RELEASE_BODY": "word " * 400,
            "RELEASE_PRERELEASE": "true",
        },
    )
    payload = json.loads(result.stdout)
    description = payload["embeds"][0]["description"]
    assert description.endswith("…")
    assert len(description) <= 400
    assert payload["embeds"][0]["title"].startswith("Pre-release")


def test_workflows_keep_untrusted_fields_out_of_run_blocks() -> None:
    for path in (RELEASES, CONTRIBUTE, VOUCH):
        workflow = load_workflow(path)
        for block in run_blocks(workflow):
            assert "${{ github.event.pull_request.title }}" not in block
            assert "${{ github.event.release.body }}" not in block
            assert "${{ github.event.pull_request.body }}" not in block


def test_contribute_workflow_is_locked_down() -> None:
    workflow = load_workflow(CONTRIBUTE)
    assert workflow["permissions"] == {}
    job = workflow["jobs"]["pr-merged"]
    assert job["permissions"] == {}
    assert job["if"] == "github.event.pull_request.merged == true"
    checkout = job["steps"][0]
    assert checkout["with"]["ref"] == "${{ github.event.repository.default_branch }}"
    assert checkout["with"]["persist-credentials"] is False
    notify = job["steps"][1]
    assert notify["env"]["PR_TITLE"] == "${{ github.event.pull_request.title }}"
    assert "github.event.pull_request.title" not in notify["run"]
    trigger = workflow[True]["pull_request_target"]
    assert trigger["types"] == ["closed"]
    assert trigger["branches"] == ["main"]


def test_release_workflow_skips_without_checking_out_untrusted_code() -> None:
    workflow = load_workflow(RELEASES)
    assert workflow["permissions"] == {"contents": "read"}
    triggers = workflow[True]
    assert triggers["release"]["types"] == ["published"]
    assert triggers["workflow_run"]["workflows"] == ["Release"]
    notify = workflow["jobs"]["notify"]["steps"][1]
    assert notify["env"]["RELEASE_BODY"] == "${{ github.event.release.body }}"
    assert "python3 .github/scripts/discord_notify.py release" in notify["run"]
