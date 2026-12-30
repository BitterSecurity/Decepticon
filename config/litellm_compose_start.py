"""Start the published LiteLLM image as a non-root runtime user.

Compose starts this wrapper as root because the published image keeps Prisma
under mode 0700 `/root`. The wrapper opens traverse on `/root` when needed,
drops to `DECEPTICON_LITELLM_USER`, then execs the image startup.
"""

from __future__ import annotations

import os
import stat
import sys
from pathlib import Path

_DEFAULT_USER = "10001:10001"
_DEFAULT_HOME = "/tmp/decepticon-home"
_STARTUP = "/app/litellm_startup.py"


def parse_runtime_user(value: str) -> tuple[int, int]:
    parts = value.split(":")
    if len(parts) != 2:
        raise SystemExit("DECEPTICON_LITELLM_USER must be a non-root numeric UID:GID")
    try:
        uid = int(parts[0])
        gid = int(parts[1])
    except ValueError:
        raise SystemExit("DECEPTICON_LITELLM_USER must be a non-root numeric UID:GID") from None
    if uid <= 0 or gid <= 0:
        raise SystemExit("DECEPTICON_LITELLM_USER must be a non-root numeric UID:GID")
    return uid, gid


def _can_traverse(path: Path, uid: int, gid: int) -> bool:
    info = path.stat()
    mode = info.st_mode
    if info.st_uid == uid:
        return bool(mode & stat.S_IXUSR)
    if info.st_gid == gid:
        return bool(mode & stat.S_IXGRP)
    return bool(mode & stat.S_IXOTH)


def open_root_traverse(uid: int, gid: int) -> None:
    root = Path("/root")
    if not root.exists():
        return
    if _can_traverse(root, uid, gid):
        return
    os.chmod(root, 0o711)


def drop_privileges(uid: int, gid: int) -> None:
    if os.geteuid() == 0:
        os.setgroups([gid])
        os.setgid(gid)
        os.setuid(uid)
    if os.geteuid() == 0 or os.getegid() == 0:
        raise SystemExit("LiteLLM wrapper failed to drop root privileges")
    if os.geteuid() != uid or os.getegid() != gid:
        raise SystemExit("LiteLLM wrapper dropped to the wrong runtime user")


def prepare_home() -> None:
    home = Path(os.environ.get("HOME") or _DEFAULT_HOME)
    if not home.is_absolute():
        raise SystemExit("LiteLLM HOME must be an absolute writable path")
    os.environ["HOME"] = str(home)
    home.mkdir(parents=True, mode=0o700, exist_ok=True)
    info = home.stat(follow_symlinks=False)
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o077:
        raise SystemExit("LiteLLM HOME must be owned by the runtime user with mode 0700")


def require_readable_credentials() -> None:
    for key in (
        "CLAUDE_CODE_CREDENTIALS_PATH",
        "CODEX_AUTH_PATH",
        "GROK_AUTH_PATH",
        "GEMINI_TOKENS_PATH",
        "COPILOT_TOKENS_PATH",
        "GROK_TOKENS_PATH",
        "PERPLEXITY_TOKENS_PATH",
        "GOOGLE_APPLICATION_CREDENTIALS",
    ):
        value = os.environ.get(key, "")
        if not value:
            continue
        path = Path(value)
        try:
            credential = path.lstat()
        except FileNotFoundError:
            raise SystemExit(f"{key} mount is missing") from None
        if (
            stat.S_ISCHR(credential.st_mode)
            and credential.st_rdev == Path("/dev/null").stat().st_rdev
        ):
            continue
        if not stat.S_ISREG(credential.st_mode):
            raise SystemExit(f"{key} mount must be a regular file or /dev/null")
        if credential.st_size and not os.access(path, os.R_OK):
            raise SystemExit(
                f"{key} is unreadable by the LiteLLM runtime user; set "
                "DECEPTICON_LITELLM_USER to the file owner's non-root UID:GID"
            )


def main() -> None:
    uid, gid = parse_runtime_user(os.environ.get("DECEPTICON_LITELLM_USER", _DEFAULT_USER))
    if os.geteuid() == 0:
        open_root_traverse(uid, gid)
        drop_privileges(uid, gid)
    elif os.geteuid() != uid or os.getegid() != gid:
        raise SystemExit("LiteLLM wrapper is not running as the selected runtime user")
    prepare_home()
    require_readable_credentials()
    os.execv(sys.executable, [sys.executable, _STARTUP, *sys.argv[1:]])


if __name__ == "__main__":
    main()
