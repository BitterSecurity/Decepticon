#!/usr/bin/env python3
"""Bind a restored disposable v2 home to its new path, project and ports."""

import os
import pathlib
import re
import sys
import tempfile


def fail(reason: str) -> None:
    raise SystemExit(f"restored home remains unbound: {reason}")


if len(sys.argv) != 7:
    fail("expected provenance, staged home, final home, target project, port base and source env")
provenance_path, staged_home_text, final_home_text, target_project, port_text, source_env_text = (
    sys.argv[1:]
)
staged_home = pathlib.Path(staged_home_text)
final_home = pathlib.Path(final_home_text)
source_env = pathlib.Path(source_env_text)
if not re.fullmatch(r"dcrollback[a-z0-9]+", target_project) or len(target_project) > 32:
    fail("non-disposable target project")
if not port_text.isdecimal() or not 20000 <= int(port_text) <= 60000:
    fail("target port base outside 20000..60000")
meta_lines = pathlib.Path(provenance_path).read_text().splitlines()
if len(meta_lines) != 2:
    fail("invalid provenance")
meta = dict(line.split("=", 1) for line in meta_lines)
old_home = meta["source_root"] + "/user/.decepticon"
old_project = meta["source_project"]
lines = source_env.read_text().splitlines()
keys: dict[str, tuple[int, str]] = {}
for index, line in enumerate(lines):
    if line and not line.startswith("#") and "=" in line:
        key, value = line.split("=", 1)
        if key in keys:
            fail(f"duplicate .env key: {key}")
        keys[key] = (index, value)
for key, value in {
    "DECEPTICON_HOME": old_home,
    "DECEPTICON_COMPOSE_PROJECT": old_project,
    "DECEPTICON_VERSION": "2.2.2",
}.items():
    if key not in keys or keys[key][1] != value:
        fail(f"source binding mismatch: {key}")
replacements = {
    "DECEPTICON_HOME": str(final_home),
    "DECEPTICON_COMPOSE_PROJECT": target_project,
    "DECEPTICON_STACK_NAME": target_project,
}
for offset, key in enumerate(
    (
        "LITELLM_PORT",
        "POSTGRES_PORT",
        "NEO4J_HTTP_PORT",
        "NEO4J_BOLT_PORT",
        "LANGGRAPH_PORT",
        "WEB_PORT",
        "TERMINAL_PORT",
        "SKILLOGY_REST_PORT",
        "BHCE_PORT",
    )
):
    replacements[key] = str(int(port_text) + offset)
for key, value in replacements.items():
    if key in keys:
        lines[keys[key][0]] = f"{key}={value}"
    else:
        lines.append(f"{key}={value}")
source_project_token = re.compile(rf"(?<![A-Za-z0-9]){re.escape(old_project)}(?![A-Za-z0-9])")
if any(old_home in line or source_project_token.search(line) for line in lines):
    fail("reference to source installation remains")
target_env = staged_home / ".env"
if target_env.exists() or target_env.is_symlink():
    fail("target .env already exists")
with tempfile.NamedTemporaryFile(
    mode="w", encoding="utf-8", dir=staged_home, prefix=".env.bound-", delete=False
) as stage:
    stage_path = pathlib.Path(stage.name)
    try:
        stage.write("\n".join(lines) + "\n")
        stage.flush()
        os.fchmod(stage.fileno(), 0o600)
        os.fsync(stage.fileno())
        os.link(stage_path, target_env)
    finally:
        stage_path.unlink(missing_ok=True)
print("restored home bound to disposable target")
