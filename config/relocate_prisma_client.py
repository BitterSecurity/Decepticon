"""Keep the pinned Prisma Python client's generated paths with its moved engines."""

from __future__ import annotations

import sys
from pathlib import Path

from prisma import client


def relocate(source: Path, target: Path) -> None:
    client_path = Path(client.__file__)
    content = client_path.read_text()
    marker = "BINARY_PATHS = model_parse(BinaryPaths, "
    start = content.index(marker)
    end = content.index("\n", start)
    old_line = content[start:end]
    old_prefix = str(source) + "/"
    if old_prefix not in old_line:
        raise RuntimeError("Generated Prisma client does not reference the selected CLI cache")
    new_line = old_line.replace(old_prefix, str(target) + "/")
    client_path.write_text(content[:start] + new_line + content[end:])
    if old_prefix in client_path.read_text():
        raise RuntimeError("Generated Prisma client retains a stale CLI cache path")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("usage: relocate_prisma_client.py SOURCE_NODE_MODULES TARGET_NODE_MODULES")
    relocate(Path(sys.argv[1]), Path(sys.argv[2]))
