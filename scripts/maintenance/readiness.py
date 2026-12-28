#!/usr/bin/env python3
"""Read GitHub metadata into a Markdown review queue. Never approve or publish."""

import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Any
from urllib.parse import quote

REPO = "BitterSecurity/Decepticon"
API = f"repos/{REPO}"
WEB = f"https://github.com/{REPO}"
Row = dict[str, Any]
SECURITY = {
    1141: "Dependency advisories",
    1458: "Fail-closed authorization",
    1476: "Windows private host state",
    1564: "New session scope metadata",
    1573: "Approval of built artifacts",
}
GATES = {
    1444: "Compare historical sessions, including ones without scope metadata; report unsupported identities",
    1493: "Verify stopped workspace file interoperability and refusal to overwrite",
    1578: "Check interruption recovery and corruption rejection; files are not a session or database backup",
    1254: "Demonstrate session and database restore, upgrade and rollback without data loss",
    1390: "Confirm least privilege and private file ownership on each supported platform",
    1404: "Verify revocation, restart and failed persistence without disclosing credentials",
    1456: "Surface provider policy refusals and stop; no retry or fallback on refusal",
}


def api(path: str, paginated: bool = False, *, select: str = ".") -> Any:
    command = ["gh", "api", path]
    if not paginated:
        return json.loads(subprocess.check_output(command, text=True))
    # gh before 2.48 lacks --slurp. Parse successive arrays without assuming line boundaries.
    raw = subprocess.check_output([*command, "--paginate", "--jq", select], text=True)
    decoder = json.JSONDecoder()
    rows = []
    offset = 0
    nonspace = re.compile(r"\S")
    while match := nonspace.search(raw, offset):
        page, offset = decoder.raw_decode(raw, match.start())
        if not isinstance(page, list):
            raise RuntimeError(f"Expected a list page from {path}")
        rows.extend(page)
    if not offset:
        raise RuntimeError(f"No pages from {path}")
    return rows


def dependencies(pr: Row) -> set[int]:
    declared = re.findall(r"^\s*depends on:?\s+(.+)$", pr.get("body") or "", re.I | re.M)
    return {int(n) for line in declared for n in re.findall(r"(?<![\w/])#(\d+)", line)}


def classify_prs(pulls: list[Row]) -> dict[int, str]:
    # A fork with a same-named head is not a parent. Several PRs can share one head.
    heads: dict[str, list[int]] = {}
    for pr in pulls:
        if not pr["isCrossRepository"]:
            heads.setdefault(pr["headRefName"], []).append(pr["number"])
    numbers = {pr["number"] for pr in pulls}
    graph = {}
    flags: dict[int, list[str]] = {}
    for pr in pulls:
        n = pr["number"]
        flags[n] = []
        if pr["isDraft"]:
            flags[n].append("draft")
        if pr["reviewDecision"] == "CHANGES_REQUESTED":
            flags[n].append("changes requested")
        base = pr["baseRefName"]
        parents = heads.get(base, []) if base != "main" else []
        if base != "main" and not parents:
            flags[n].append("no open parent PR; check replacement or retirement")
        declared = dependencies(pr)
        if declared - numbers:
            flags[n].append("verify external dependencies: " + links(declared - numbers))
        graph[n] = set(parents) | (declared & numbers)
        if graph[n]:
            flags[n].append("depends on " + links(graph[n]))
    for start in graph:
        pending = list(graph[start])
        visited = set()
        while pending:
            node = pending.pop()
            if node == start:
                flags[start].append("dependency cycle")
                break
            if node not in visited:
                visited.add(node)
                pending.extend(graph[node] - visited)
    return {n: "; ".join(notes) or "check review and CI" for n, notes in flags.items()}


def links(numbers: set[int]) -> str:
    return ", ".join(f"[#{n}]({WEB}/issues/{n})" for n in sorted(numbers)) or "none"


def review_queue() -> None:
    issues = [
        i for i in api(f"{API}/issues?state=open&per_page=100", True) if "pull_request" not in i
    ]
    print(f"\n## Issues ({len(issues)} open)\n")
    for field, label in (("labels", "Without labels"), ("assignees", "Unassigned")):
        missing = {i["number"] for i in issues if not i[field]}
        print(f"- {label} ({len(missing)}): {links(missing)}")
    # gh paginates GraphQL review decisions, avoiding a reviews request per PR.
    fields = (
        "number,headRefName,baseRefName,isCrossRepository,isDraft,reviewDecision,assignees,body"
    )
    pulls = json.loads(
        subprocess.check_output(
            [
                "gh",
                "pr",
                "list",
                "-R",
                REPO,
                "--state",
                "open",
                "--limit",
                "10000",
                "--json",
                fields,
            ],
            text=True,
        )
    )
    if len(pulls) >= 10000:
        raise RuntimeError("Open PR list may be truncated")
    classifications = classify_prs(pulls)
    print(f"\n## Reviews ({len(pulls)} open, {sum(p['isDraft'] for p in pulls)} drafts)\n")
    print("| PR | Assignee | Blocker or next review |\n|---|---|---|")
    for pr in pulls:
        owner = ", ".join(u["login"] for u in pr["assignees"]) or "unassigned"
        n = pr["number"]
        print(f"| [#{n}]({WEB}/pull/{n}) | {owner} | {classifications[n]} |")


def release_evidence() -> None:
    tag = api(f"{API}/releases/latest")["tag_name"]
    if not re.fullmatch(r"v\d+\.\d+\.\d+", tag):
        raise RuntimeError("Expected a final OSS release tag")
    tag_sha = api(f"{API}/commits/{quote(tag, safe='')}")["sha"]
    print(f"\n## Latest final: [{tag}]({WEB}/releases/tag/{tag}) (`{tag_sha}`)\n")
    dev_base = (Path(__file__).resolve().parents[2] / "VERSION").read_text().strip()
    if dev_base == tag.removeprefix("v"):
        print(f"Dev-version base `VERSION` is current: `{dev_base}-dev`.\n")
    else:
        print(
            f"**Stale dev-version base:** `VERSION` is `{dev_base}` but the latest "
            f"final is `{tag}`; open the post-release sync PR (see RELEASE.md).\n"
        )
    print(
        "Ancestry does not establish affected versions, backports or artifact verification. Review those separately.\n"
    )
    print("| Security fix | Source | Merge commit in tag |\n|---|---|---|")
    for n, title in SECURITY.items():
        pr = api(f"{API}/pulls/{n}")
        included = "unknown"
        if pr["merged_at"] and pr["merge_commit_sha"]:
            status = api(f"{API}/compare/{pr['merge_commit_sha']}...{tag_sha}?per_page=1")["status"]
            included = {"ahead": "yes", "identical": "yes", "behind": "no", "diverged": "no"}[
                status
            ]
        state = "merged" if pr["merged_at"] else "not merged"
        print(f"| [#{n}]({WEB}/pull/{n}) {title} | {state} | {included} |")
    print(
        "\n## Evidence required before sign-off\n\nClosure or merge alone does not satisfy a gate.\n"
    )
    for n, action in GATES.items():
        item = api(f"{API}/issues/{n}")
        state = "merged" if item.get("pull_request", {}).get("merged_at") else item["state"]
        print(f"- [#{n}]({WEB}/issues/{n}) ({state}): {action}.")


def main() -> None:
    sha = api(f"{API}/commits/main")["sha"]
    checks = api(f"{API}/commits/{sha}/check-runs?per_page=100", True, select=".check_runs")
    print(f"# Repository readiness: [main `{sha}`]({WEB}/commit/{sha})\n")
    print(
        "Reported checks only, not branch-protection membership. Missing is unknown; skipped is not passed.\n"
    )
    for check in checks:
        name = " ".join(check["name"].split()).replace("`", "'")
        print(f"- `{name}`: {check['conclusion'] or check['status']}")
    if not any(c["name"] == "CI OK (required status)" for c in checks):
        print("- CI OK (required status): missing")
    release_evidence()
    review_queue()


if __name__ == "__main__":
    try:
        main()
    except (
        OSError,
        subprocess.CalledProcessError,
        ValueError,
        RuntimeError,
        KeyError,
        TypeError,
    ) as exc:
        sys.exit(f"readiness: {exc}")
