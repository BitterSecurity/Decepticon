"""Exercise publication with the same gh command boundary as the workflow."""

import base64
import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parent))
import publish

HISTORY = "# History\n\n## [Unreleased]\n\n## [3.0.0] — 2027-01-01\nKeep every released byte.\n"
ROW = {
    "number": 2501,
    "title": "fix: preserve `literal` $(printf unsafe)",
    "mergedAt": "2027-01-02T00:00:00Z",
    "url": "https://github.com/BitterSecurity/Decepticon/pull/2501",
    "labels": [],
}


class FakeGitHub:
    def __init__(self, state=None):
        self.state = state or {"calls": [], "branch": None, "review": None, "content": HISTORY}

    def __call__(self, endpoint, method="GET", data=None):
        s = self.state
        s["calls"].append([endpoint, method, data])
        if endpoint.startswith("pulls?state=open"):
            return [s["review"]] if s["review"] else []
        if endpoint.startswith("pulls?state=all"):
            return [
                {
                    "number": ROW["number"],
                    "title": ROW["title"],
                    "merged_at": ROW["mergedAt"],
                    "html_url": ROW["url"],
                    "labels": [],
                    "head": {"ref": "feature/fix"},
                }
            ]
        if endpoint == "git/ref/heads/main":
            return {"object": {"sha": "main"}}
        if endpoint.startswith("contents/"):
            text = HISTORY if endpoint.endswith("ref=main") else s["content"]
            return {"encoding": "base64", "content": base64.b64encode(text.encode()).decode()}
        if endpoint.startswith("git/matching-refs/"):
            return (
                [{"ref": "refs/heads/automation/changelog", "object": {"sha": s["branch"]}}]
                if s["branch"]
                else []
            )
        if endpoint.startswith("compare/"):
            return {"status": "ahead", "files": s.get("files", [{"filename": "CHANGELOG.md"}])}
        if endpoint == "git/commits/main":
            return {"tree": {"sha": "main-tree"}}
        if endpoint == "git/blobs":
            s["content"] = data["content"]
            return {"sha": "blob"}
        if endpoint == "git/trees":
            return {"sha": "tree"}
        if endpoint == "git/commits":
            return {"sha": "generated"}
        if endpoint == "git/refs":
            s["branch"] = data["sha"]
            return {"ref": data["ref"]}
        if endpoint == "git/refs/heads/automation/changelog":
            if s.get("race"):
                raise RuntimeError("reference update is not a fast-forward")
            s["branch"] = data["sha"]
            return {}
        if endpoint == "pulls" and method == "POST":
            if s.get("deny_pr"):
                raise RuntimeError("GitHub Actions is not permitted to create pull requests")
            s["review"] = {
                "html_url": "https://github.com/BitterSecurity/Decepticon/pull/2502",
                "title": data["title"],
                "head": {"ref": data["head"], "repo": {"full_name": publish.REPO}},
            }
            return s["review"]
        raise AssertionError((endpoint, method, data))


@pytest.fixture
def github(monkeypatch):
    fake = FakeGitHub()
    monkeypatch.setattr(publish, "api", fake)
    monkeypatch.setattr(publish.sync, "merged_prs", lambda repo: [ROW])
    return fake


def writes(fake):
    return [call for call in fake.state["calls"] if call[1] != "GET"]


def test_creates_one_ready_review_and_repeated_runs_do_not_write(github):
    assert publish.publish().endswith("/2502")
    assert github.state["content"].endswith(HISTORY[HISTORY.index("## [3.0.0]") :])
    assert "PR #2501" in github.state["content"]
    commit = next(call[2] for call in writes(github) if call[0] == "git/commits")
    assert commit["parents"] == ["main"]
    pr = next(call[2] for call in writes(github) if call[0] == "pulls")
    assert pr["draft"] is False and pr["base"] == "main"
    before = len(writes(github))
    publish.publish()
    assert len(writes(github)) == before


def test_no_change_performs_no_remote_writes(github, monkeypatch):
    monkeypatch.setattr(publish.sync, "merged_prs", lambda repo: [])
    assert publish.publish() is None
    assert writes(github) == []


def test_resumes_after_pr_creation_permission_failure(github):
    github.state["deny_pr"] = True
    with pytest.raises(RuntimeError, match="not permitted"):
        publish.publish()
    assert github.state["branch"] == "generated"
    github.state["deny_pr"] = False
    publish.publish()
    assert len([call for call in writes(github) if call[0] == "git/commits"]) == 1
    assert github.state["review"] is not None


def test_refuses_unrelated_branch_edits_before_writing(github):
    github.state.update(branch="other", files=[{"filename": "src/app.rs"}])
    with pytest.raises(ValueError, match="unrelated changes"):
        publish.publish()
    assert writes(github) == []


def test_preserves_concurrent_updates_and_never_force_pushes(github):
    github.state.update(branch="other", race=True)
    with pytest.raises(RuntimeError, match="fast-forward"):
        publish.publish()
    update = next(call[2] for call in writes(github) if call[1] == "PATCH")
    assert update["force"] is False
    assert github.state["branch"] == "other"
    commit = next(call[2] for call in writes(github) if call[0] == "git/commits")
    assert commit["parents"] == ["other", "main"]


def test_refuses_second_manual_sync_review(github):
    github.state["review"] = {
        "title": "docs(changelog): sync manual batch",
        "head": {"ref": "manual-sync", "repo": {"full_name": publish.REPO}},
    }
    with pytest.raises(ValueError, match="another changelog"):
        publish.publish()
    assert writes(github) == []


def test_actual_workflow_shell_uses_generator_without_touching_checkout(tmp_path):
    fake = tmp_path / "gh"
    fake.write_text(
        f'#!{sys.executable}\nimport runpy\nrunpy.run_path({str(Path(__file__).resolve())!r}, run_name="__main__")\n'
    )
    fake.chmod(0o755)
    state = tmp_path / "state.json"
    state.write_text(json.dumps(FakeGitHub().state))
    summary = tmp_path / "summary.md"
    env = dict(
        os.environ,
        PATH=str(tmp_path) + os.pathsep + os.environ["PATH"],
        FAKE_GH_STATE=str(state),
        GITHUB_STEP_SUMMARY=str(summary),
    )
    root = Path(__file__).resolve().parents[2]
    workflow = (root / ".github/workflows/changelog-append.yml").read_text()
    script = workflow.split("        run: |\n", 1)[1]
    script = "\n".join(line[10:] for line in script.splitlines())
    before = (root / "CHANGELOG.md").read_bytes()
    for _ in range(2):
        subprocess.run(
            ["bash", "-c", script], cwd=root, env=env, check=True, capture_output=True, text=True
        )
    result = json.loads(state.read_text())
    assert summary.read_text().count("/pull/2502") == 2
    assert len([c for c in result["calls"] if c[:2] == ["git/commits", "POST"]]) == 1
    assert (root / "CHANGELOG.md").read_bytes() == before


if __name__ == "__main__":
    state_path = Path(os.environ["FAKE_GH_STATE"])
    github = FakeGitHub(json.loads(state_path.read_text()))
    arguments = sys.argv[1:]
    endpoint = arguments[1].removeprefix(f"repos/{publish.REPO}/")
    method = arguments[arguments.index("--method") + 1] if "--method" in arguments else "GET"
    payload = json.load(sys.stdin) if "--input" in arguments else None
    result = github(endpoint, method, payload)
    state_path.write_text(json.dumps(github.state))
    print(json.dumps(result))
