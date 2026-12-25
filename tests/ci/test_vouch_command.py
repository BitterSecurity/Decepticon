"""Execute the real /vouch workflow script against an in-memory GitHub API."""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/vouch-command.yml"
HEADER = "# Vouched Contributors\n"

HARNESS = r"""
const fs = require('fs');
const [scriptPath, scenarioJson] = process.argv.slice(2);
const run = new (Object.getPrototypeOf(async function () {}).constructor)(
  'github', 'context', fs.readFileSync(scriptPath, 'utf8'));
const scenario = JSON.parse(scenarioJson);
const store = { content: scenario.initial, sha: 0, commits: 0 };
const log = [];
const tick = () => new Promise((resolve) => setImmediate(resolve));
const fail = (status, message) => Object.assign(new Error(message), { status });

function client(author) {
  return {
    graphql: async (query, vars) => {
      await tick();
      if (query.includes('addDiscussionComment')) log.push({ author, comment: vars.body });
      if (query.includes('closeDiscussion')) log.push({ author, closed: true });
      return { repository: { discussion: { id: `D_${author}` } } };
    },
    rest: {
      git: {},
      repos: {
        getCollaboratorPermissionLevel: async () => ({ data: { permission: 'admin' } }),
        getBranch: async () => ({ data: {} }),
        getContent: async () => {
          await tick();
          if (scenario.readFails) throw fail(404, 'Not Found');
          return { data: { content: Buffer.from(store.content).toString('base64'), sha: String(store.sha) } };
        },
        createOrUpdateFileContents: async (args) => {
          await tick();
          if (args.sha !== String(store.sha)) throw fail(409, 'sha does not match');
          store.content = Buffer.from(args.content, 'base64').toString('utf-8');
          store.sha += 1;
          store.commits += 1;
          return { data: {} };
        },
      },
    },
  };
}

const context = (author) => ({
  repo: { owner: 'BitterSecurity', repo: 'Decepticon' },
  payload: {
    comment: { user: { login: 'maintainer' } },
    discussion: { number: 1, user: { login: author } },
    repository: { default_branch: 'main' },
  },
});

Promise.allSettled(scenario.authors.map((a) => run(client(a), context(a)))).then((results) => {
  const errors = results.filter((r) => r.status === 'rejected').map((r) => String(r.reason.message));
  process.stdout.write('\nRESULT ' + JSON.stringify({ content: store.content, commits: store.commits, log, errors }) + '\n');
});
"""


def vouch_script() -> str:
    workflow = yaml.safe_load(WORKFLOW.read_text())
    return workflow["jobs"]["process-vouch"]["steps"][0]["with"]["script"]


def run_vouch(
    tmp_path: Path, authors: list[str], initial: str = HEADER, read_fails: bool = False
) -> dict:
    node = shutil.which("node")
    if node is None:
        pytest.skip("node is required to execute the github-script body")
    script = tmp_path / "vouch.js"
    script.write_text(vouch_script())
    harness = tmp_path / "harness.js"
    harness.write_text(HARNESS)
    scenario = json.dumps({"authors": authors, "initial": initial, "readFails": read_fails})
    output = subprocess.run(
        [node, str(harness), str(script), scenario], check=True, capture_output=True, text=True
    ).stdout
    return json.loads(output.rsplit("RESULT ", 1)[1])


def test_concurrent_vouches_all_land(tmp_path: Path) -> None:
    authors = [f"contributor{i}" for i in range(5)]
    result = run_vouch(tmp_path, authors)
    assert result["errors"] == []
    assert sorted(result["content"].split()[3:]) == authors
    assert result["commits"] == len(authors)
    for author in authors:
        assert {"author": author, "closed": True} in result["log"]


def test_unreadable_vouch_list_fails_the_run(tmp_path: Path) -> None:
    result = run_vouch(tmp_path, ["contributor"], read_fails=True)
    assert result["errors"] == ["Not Found"]
    assert result["log"] == []


def test_already_vouched_closes_without_commit(tmp_path: Path) -> None:
    result = run_vouch(tmp_path, ["Contributor"], initial=HEADER + "contributor\n")
    assert result["errors"] == []
    assert result["commits"] == 0
    assert result["log"] == [
        {
            "author": "Contributor",
            "comment": "@Contributor is already vouched. They can submit pull requests.",
        },
        {"author": "Contributor", "closed": True},
    ]


def test_runs_are_not_queued_behind_a_concurrency_group() -> None:
    workflow = yaml.safe_load(WORKFLOW.read_text())
    assert "concurrency" not in workflow
    assert "concurrency" not in workflow["jobs"]["process-vouch"]
