#!/usr/bin/env python3
"""Build and post Discord webhook payloads from environment variables.

Workflows pass untrusted GitHub fields through ``env:`` and this helper
serializes JSON with the standard library. The webhook URL is read from
the environment and is never printed.
"""

from __future__ import annotations

import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

WEBHOOK_ENV = {
    "release": "DISCORD_RELEASES_WEBHOOK",
    "pr-merged": "DISCORD_CONTRIBUTE_WEBHOOK",
    "vouch": "DISCORD_CONTRIBUTE_WEBHOOK",
}
WEBHOOK_PREFIXES = (
    "https://discord.com/api/webhooks/",
    "https://discordapp.com/api/webhooks/",
    "https://canary.discord.com/api/webhooks/",
    "https://ptb.discord.com/api/webhooks/",
)
TITLE_LIMIT = 256
DESCRIPTION_LIMIT = 400
FIELD_LIMIT = 1024
USER_AGENT = "Decepticon-Discord-Notify"


def env(name: str) -> str:
    return os.environ.get(name, "")


def truncate(text: str, limit: int) -> str:
    cleaned = " ".join(text.replace("\r\n", "\n").replace("\r", "\n").split())
    if len(cleaned) <= limit:
        return cleaned
    if limit <= 1:
        return cleaned[:limit]
    return cleaned[: limit - 1].rstrip() + "…"


def webhook_url(mode: str) -> str | None:
    secret_name = WEBHOOK_ENV[mode]
    value = env(secret_name).strip()
    if not value:
        print(f"{secret_name} is unset; skipping Discord notification.")
        return None
    if not value.startswith(WEBHOOK_PREFIXES):
        print(f"{secret_name} is not a Discord webhook URL; skipping.")
        return None
    return value


def embed_payload(
    *,
    title: str,
    url: str,
    description: str,
    fields: list[tuple[str, str]],
    color: int,
) -> dict[str, Any]:
    embed: dict[str, Any] = {
        "title": truncate(title, TITLE_LIMIT) or "Notification",
        "description": truncate(description, DESCRIPTION_LIMIT),
        "color": color,
        "fields": [
            {
                "name": truncate(name, TITLE_LIMIT) or "Field",
                "value": truncate(value, FIELD_LIMIT) or "—",
                "inline": True,
            }
            for name, value in fields
        ],
    }
    if url.startswith("https://"):
        embed["url"] = url
    return {"embeds": [embed]}


def release_fields_from_event() -> dict[str, str]:
    return {
        "name": env("RELEASE_NAME"),
        "tag": env("RELEASE_TAG"),
        "url": env("RELEASE_URL"),
        "author": env("RELEASE_AUTHOR"),
        "body": env("RELEASE_BODY"),
        "prerelease": env("RELEASE_PRERELEASE"),
    }


def fetch_published_release() -> dict[str, str] | None:
    repo = env("GITHUB_REPOSITORY").strip()
    tag = env("WORKFLOW_TAG").strip()
    token = env("GH_TOKEN").strip()
    if not repo or "/" not in repo or not tag or not token:
        print("Release lookup is missing repository, tag, or token; skipping.")
        return None
    if any(ch in tag for ch in (" ", "\n", "\r", "\t", "..")):
        print("Release tag failed validation; skipping.")
        return None
    encoded_tag = urllib.parse.quote(tag, safe="")
    request = urllib.request.Request(
        f"https://api.github.com/repos/{repo}/releases/tags/{encoded_tag}",
        headers={
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {token}",
            "User-Agent": USER_AGENT,
            "X-GitHub-Api-Version": "2022-11-28",
        },
        method="GET",
    )
    try:
        with urllib.request.urlopen(request, timeout=20) as response:
            payload = json.loads(response.read().decode("utf-8"))
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError, UnicodeDecodeError):
        print("Could not load the published release; skipping Discord notification.")
        return None
    if not isinstance(payload, dict) or payload.get("draft") is True:
        print("Release is missing or still a draft; skipping Discord notification.")
        return None
    author = payload.get("author")
    login = author.get("login") if isinstance(author, dict) else ""
    return {
        "name": str(payload.get("name") or ""),
        "tag": str(payload.get("tag_name") or tag),
        "url": str(payload.get("html_url") or ""),
        "author": str(login or ""),
        "body": str(payload.get("body") or ""),
        "prerelease": "true" if payload.get("prerelease") is True else "false",
    }


def release_payload() -> dict[str, Any] | None:
    fields = release_fields_from_event()
    if env("EVENT_NAME") == "workflow_run":
        fetched = fetch_published_release()
        if fetched is None:
            return None
        fields = fetched
    tag = fields["tag"] or "release"
    name = fields["name"] or tag
    notes = fields["body"] or "No release notes."
    kind = "Pre-release" if fields["prerelease"].lower() == "true" else "Release"
    return embed_payload(
        title=f"{kind} {name}",
        url=fields["url"],
        description=notes,
        fields=[
            ("Tag", tag),
            ("Author", fields["author"] or "unknown"),
        ],
        color=0x2ECC71,
    )


def pr_merged_payload() -> dict[str, Any]:
    number = env("PR_NUMBER") or "?"
    title = env("PR_TITLE") or f"Pull request #{number}"
    repo = env("REPOSITORY")
    heading = f"Merged #{number}: {title}"
    if repo:
        heading = f"{repo} #{number}: {title}"
    return embed_payload(
        title=heading,
        url=env("PR_URL"),
        description=title,
        fields=[
            ("Author", env("PR_AUTHOR") or "unknown"),
            ("Merged by", env("PR_MERGED_BY") or "unknown"),
        ],
        color=0x5865F2,
    )


def vouch_payload() -> dict[str, Any]:
    handle = env("VOUCH_HANDLE") or "unknown"
    return embed_payload(
        title=f"Vouched @{handle}",
        url=env("VOUCH_DISCUSSION_URL"),
        description=f"{handle} can now submit pull requests.",
        fields=[
            ("Contributor", handle),
            ("Vouched by", env("VOUCH_BY") or "unknown"),
        ],
        color=0xF1C40F,
    )


def build_payload(mode: str) -> dict[str, Any] | None:
    if mode == "release":
        return release_payload()
    if mode == "pr-merged":
        return pr_merged_payload()
    if mode == "vouch":
        return vouch_payload()
    raise ValueError(f"unknown mode: {mode}")


def post_webhook(url: str, payload: dict[str, Any]) -> int:
    body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    request = urllib.request.Request(
        url,
        data=body,
        headers={
            "Content-Type": "application/json",
            "User-Agent": USER_AGENT,
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=20) as response:
            print(f"Discord notification sent (HTTP {response.status}).")
            return 0
    except urllib.error.HTTPError as exc:
        print(f"Discord notification failed (HTTP {exc.code}).")
        return 1
    except (urllib.error.URLError, TimeoutError):
        print("Discord notification failed (network error).")
        return 1


def main(argv: list[str]) -> int:
    dry_run = "--dry-run" in argv
    args = [arg for arg in argv[1:] if arg != "--dry-run"]
    if len(args) != 1 or args[0] not in WEBHOOK_ENV:
        print("usage: discord_notify.py [--dry-run] {release|pr-merged|vouch}", file=sys.stderr)
        return 2
    mode = args[0]
    url = webhook_url(mode)
    if url is None:
        return 0
    payload = build_payload(mode)
    if payload is None:
        return 0
    if dry_run:
        json.dump(payload, sys.stdout, ensure_ascii=False)
        sys.stdout.write("\n")
        return 0
    return post_webhook(url, payload)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
