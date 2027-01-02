#!/usr/bin/env python3
"""Publish generated entries in one review PR, without changing the local checkout."""

from __future__ import annotations

import base64
import json
import subprocess

import sync

REPO = "BitterSecurity/Decepticon"
BRANCH = sync.AUTOMATION_BRANCH
TITLE = "docs(changelog): sync generated entries"
BODY = """## Why
Keep CHANGELOG.md current without hand-written entries.

## What changed
Generated from merged PR metadata by `scripts/changelog/sync.py`.
Existing release history is preserved. This PR does not publish a release.

## Verification
The publisher checks the generated result for idempotence before updating this PR.
Review the diff and complete required checks before merging. Automation does not
bypass branch protection or claim that hosted checks ran.
"""


def api(endpoint: str, method: str = "GET", data: dict | None = None):
    command = ["gh", "api", f"repos/{REPO}/{endpoint}", "--method", method]
    if data is not None:
        command += ["--input", "-"]
    result = subprocess.run(
        command,
        input=json.dumps(data) if data is not None else None,
        text=True,
        stdout=subprocess.PIPE,
        check=True,
    )
    return json.loads(result.stdout) if result.stdout.strip() else None


def content(ref: str) -> str:
    file = api(f"contents/CHANGELOG.md?ref={ref}")
    if file.get("encoding") != "base64":
        raise ValueError("expected base64 CHANGELOG.md content")
    return base64.b64decode(file["content"]).decode("utf-8")


def open_review():
    reviews = []
    for page in range(1, 1001):
        rows = api(f"pulls?state=open&base=main&per_page=100&page={page}")
        for row in rows:
            if row["head"]["repo"] and row["head"]["repo"]["full_name"] == REPO:
                if sync.MECHANICAL_SYNC.match(row["title"]):
                    reviews.append(row)
        if len(rows) < 100:
            break
    else:
        raise ValueError("open PR pagination did not finish")
    if len(reviews) > 1 or any(row["head"]["ref"] != BRANCH for row in reviews):
        raise ValueError("another changelog sync review is open; consolidate it before publishing")
    return reviews[0] if reviews else None


def publish() -> str | None:
    review = open_review()
    rows = sync.merged_prs(REPO)
    main = api("git/ref/heads/main")["object"]["sha"]
    original = content(main)
    changes = sync.generate(original, rows)
    if changes.text == original:
        print("No pending changelog entries or status corrections.")
        return review["html_url"] if review else None
    if sync.generate(changes.text, rows).text != changes.text:
        raise ValueError("changelog generator is not idempotent")

    refs = api(f"git/matching-refs/heads/{BRANCH}")
    current = next((r["object"]["sha"] for r in refs if r["ref"] == f"refs/heads/{BRANCH}"), None)
    unchanged = False
    if current:
        comparison = api(f"compare/{main}...{current}")
        if len(comparison["files"]) >= 300 or any(
            file["filename"] != "CHANGELOG.md" for file in comparison["files"]
        ):
            raise ValueError("automation branch contains unrelated changes; refusing to overwrite")
        unchanged = (
            comparison["status"] in {"ahead", "identical"} and content(current) == changes.text
        )

    if not unchanged:
        base = api(f"git/commits/{main}")
        blob = api("git/blobs", "POST", {"content": changes.text, "encoding": "utf-8"})
        tree = api(
            "git/trees",
            "POST",
            {
                "base_tree": base["tree"]["sha"],
                "tree": [
                    {"path": "CHANGELOG.md", "mode": "100644", "type": "blob", "sha": blob["sha"]}
                ],
            },
        )
        parents = [current, main] if current and current != main else [main]
        commit = api(
            "git/commits",
            "POST",
            {
                "message": TITLE,
                "tree": tree["sha"],
                "parents": parents,
            },
        )
        if current:
            api(f"git/refs/heads/{BRANCH}", "PATCH", {"sha": commit["sha"], "force": False})
        else:
            api("git/refs", "POST", {"ref": f"refs/heads/{BRANCH}", "sha": commit["sha"]})

    if review is None:
        review = api(
            "pulls",
            "POST",
            {
                "title": TITLE,
                "head": BRANCH,
                "base": "main",
                "body": BODY,
                "draft": False,
            },
        )
    print(review["html_url"])
    return review["html_url"]


if __name__ == "__main__":
    publish()
