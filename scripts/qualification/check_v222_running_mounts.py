#!/usr/bin/env python3
"""Refuse a v2 backup while another running container can mount its home."""

import json
import os
import subprocess
import sys


def docker(*args: str) -> str:
    return subprocess.check_output(["docker", *args], text=True).strip()


def overlaps(left: str, right: str) -> bool:
    left = os.path.realpath(left)
    right = os.path.realpath(right)
    common = os.path.commonpath((left, right))
    return common == left or common == right


def main() -> int:
    home = sys.argv[1]
    for container in docker("ps", "-q").splitlines():
        mounts = json.loads(docker("inspect", "--format", "{{json .Mounts}}", container))
        for mount in mounts:
            if mount.get("Type") != "bind":
                continue
            source = mount.get("Source")
            if not isinstance(source, str) or not source:
                raise ValueError(f"unreadable bind source on {container}")
            if overlaps(source, home):
                print(
                    f"stop container {container} with a bind mount overlapping {home}",
                    file=sys.stderr,
                )
                return 1
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        print(f"cannot verify running bind mounts: {exc}", file=sys.stderr)
        sys.exit(1)
