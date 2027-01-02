"""Keep image path filters aligned with files copied into each Docker image."""

from __future__ import annotations

import fnmatch
import shlex
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/ci.yml"


def _image_filters() -> dict[str, list[str]]:
    workflow = yaml.load(WORKFLOW.read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
    steps = workflow["jobs"]["changes"]["steps"]
    docker = [step for step in steps if step.get("id") == "docker"]
    assert len(docker) == 1
    filters = yaml.safe_load(docker[0]["with"]["filters"])
    assert isinstance(filters, dict)
    return filters


def _local_copy_sources(dockerfile: Path) -> list[tuple[int, str]]:
    sources = []
    for line_number, line in enumerate(dockerfile.read_text(encoding="utf-8").splitlines(), 1):
        stripped = line.lstrip()
        parts = stripped.split(None, 1)
        if not parts or parts[0].upper() not in {"COPY", "ADD"}:
            continue
        assert len(parts) == 2, f"{dockerfile}:{line_number}: no local COPY operand"
        assert not stripped.rstrip().endswith("\\"), f"{dockerfile}:{line_number}: multiline COPY"
        assert not parts[1].lstrip().startswith("["), f"{dockerfile}:{line_number}: JSON COPY"
        tokens = shlex.split(stripped)
        if any(token.startswith("--from=") for token in tokens[1:]):
            continue
        operands = [token for token in tokens[1:] if not token.startswith("--")]
        assert len(operands) >= 2, f"{dockerfile}:{line_number}: no local COPY operand"
        sources.extend((line_number, operand) for operand in operands[:-1])
    return sources


def _matches_path(name: str, pattern: str) -> bool:
    """Match path segments, where only `**` can cross a directory boundary."""

    def match(parts: list[str], rules: list[str]) -> bool:
        if not rules:
            return not parts
        if rules[0] == "**":
            return any(match(parts[index:], rules[1:]) for index in range(len(parts) + 1))
        return (
            bool(parts) and fnmatch.fnmatchcase(parts[0], rules[0]) and match(parts[1:], rules[1:])
        )

    return match(name.split("/"), pattern.split("/"))


def test_copy_parser_handles_indentation_and_case(tmp_path: Path) -> None:
    dockerfile = tmp_path / "Dockerfile"
    dockerfile.write_text("  copy one.txt /app/\n\tADD two.txt /app/\nRUN true\n")
    assert _local_copy_sources(dockerfile) == [(1, "one.txt"), (2, "two.txt")]
    for unsupported in ('  copy ["one.txt", "/app/"]\n', "  copy one.txt \\\n    /app/\n"):
        dockerfile.write_text(unsupported)
        with pytest.raises(AssertionError):
            _local_copy_sources(dockerfile)


def test_docker_image_filters_cover_all_local_copy_inputs() -> None:
    filters = _image_filters()
    tracked = set(
        subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT)
        .decode("utf-8")
        .strip("\0")
        .split("\0")
    )
    missing = []
    for dockerfile in sorted((ROOT / "containers").glob("*.Dockerfile")):
        image = dockerfile.stem
        patterns = filters.get(image)
        assert patterns, f"{dockerfile}: missing Docker image filter"
        assert f"containers/{dockerfile.name}" in patterns
        assert ".dockerignore" in patterns
        for line_number, source in _local_copy_sources(dockerfile):
            relative = source.rstrip("/")
            path = ROOT / relative
            if path.is_dir():
                copied = [name for name in tracked if name.startswith(relative + "/")]
            else:
                copied = [relative] if relative in tracked else []
            assert copied, f"{dockerfile}:{line_number}: untracked or absent COPY input {source}"
            for name in copied:
                if not any(_matches_path(name, pattern) for pattern in patterns):
                    missing.append(f"{dockerfile.relative_to(ROOT)}:{line_number}: {name}")
    assert not missing, "Docker COPY inputs omitted from CI image filters:\n" + "\n".join(missing)
