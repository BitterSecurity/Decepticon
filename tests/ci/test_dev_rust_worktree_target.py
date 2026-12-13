"""dev-rust.sh must not let one worktree execute another worktree's binaries.

Regression for issue #1327: every worktree of a clone used to share one
CARGO_TARGET_DIR, so `cargo test` in worktree B could run a stale test
executable built from worktree A's divergent sources without recompiling.
"""

from __future__ import annotations

import os
import shutil
import subprocess
from collections.abc import Iterator
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
WRAPPER = ROOT / "scripts" / "dev-rust.sh"
SENTINEL = "runtime/quantum-agent/Cargo.toml"


def run(
    args: list[str], cwd: Path, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    full_env = dict(os.environ)
    full_env.pop("CARGO_TARGET_DIR", None)
    if env:
        full_env.update(env)
    return subprocess.run(
        [str(WRAPPER), *args],
        cwd=cwd,
        env=full_env,
        capture_output=True,
        text=True,
        timeout=900,
        check=False,
    )


def print_target(cwd: Path, env: dict[str, str] | None = None) -> Path:
    proc = run(["--print-target-dir"], cwd, env)
    assert proc.returncode == 0, proc.stderr
    return Path(proc.stdout.strip())


@pytest.fixture()
def linked_worktree(tmp_path: Path) -> Iterator[Path]:
    """A second worktree of this clone, created with real git plumbing."""
    if not (ROOT / SENTINEL).exists():
        pytest.skip("quantum-agent manifest not present in this checkout")
    worktree = tmp_path / "linked"
    subprocess.run(
        ["git", "worktree", "add", "--detach", str(worktree), "HEAD"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=120,
        check=True,
    )
    try:
        yield worktree
    finally:
        subprocess.run(
            ["git", "worktree", "remove", "--force", str(worktree)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
        )


def test_main_and_linked_worktree_get_distinct_targets(
    linked_worktree: Path,
) -> None:
    main_target = print_target(ROOT)
    linked_target = print_target(linked_worktree)
    assert main_target != linked_target
    assert linked_target.name.startswith("decepticon-cargo-target-")
    assert linked_target.name != "decepticon-cargo-target"
    assert linked_target.parent == main_target.parent


def test_target_is_stable_across_calls(linked_worktree: Path) -> None:
    assert print_target(linked_worktree) == print_target(linked_worktree)


def test_explicit_cargo_target_dir_override_wins(linked_worktree: Path, tmp_path: Path) -> None:
    custom = tmp_path / "operator-chosen-target"
    assert print_target(linked_worktree, {"CARGO_TARGET_DIR": str(custom)}) == custom


def test_print_target_rejects_extra_arguments(linked_worktree: Path) -> None:
    proc = run(["--print-target-dir", "test", "--lib"], linked_worktree)
    assert proc.returncode == 2


CRATE_TOML = (
    '[package]\nname = "decepticon-quantum-runtime"\nversion = "0.0.0"\n'
    'edition = "2021"\npublish = false\n'
)


def write_sentinel_test(repo: Path, test_name: str, marker: int) -> Path:
    tests_dir = repo / "runtime/quantum-agent/tests"
    tests_dir.mkdir(parents=True, exist_ok=True)
    test_file = tests_dir / "wt_sentinel.rs"
    test_file.write_text(
        f"#[test]\nfn {test_name}() {{\n    assert_eq!({marker}, {marker});\n}}\n",
        encoding="utf-8",
    )
    return test_file


def init_scratch_repo(path: Path) -> None:
    manifest_dir = path / "runtime/quantum-agent/src"
    manifest_dir.mkdir(parents=True)
    (path / "runtime/quantum-agent/Cargo.toml").write_text(CRATE_TOML, encoding="utf-8")
    (manifest_dir / "lib.rs").write_text("", encoding="utf-8")
    for command in (
        ["init", "-q", "-b", "main"],
        ["add", "-A"],
        [
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "scratch",
        ],
    ):
        subprocess.run(
            ["git", *command],
            cwd=path,
            capture_output=True,
            text=True,
            timeout=120,
            check=True,
        )


@pytest.mark.integration
def test_linked_worktree_does_not_execute_main_worktree_test_binary(
    tmp_path: Path,
) -> None:
    """Two scratch worktrees, one wrapper: each runs only its own test.

    The scratch repo mirrors the wrapper's expected layout (same package
    name, `runtime/quantum-agent/Cargo.toml`) with a std-only crate, so the
    proof exercises target-directory isolation without building the real
    dependency tree.
    """
    if shutil.which("cargo") is None:
        pytest.skip("cargo not available")
    main_repo = tmp_path / "scratch-main"
    main_repo.mkdir()
    init_scratch_repo(main_repo)
    linked_repo = tmp_path / "scratch-linked"
    subprocess.run(
        ["git", "worktree", "add", "--detach", str(linked_repo), "HEAD"],
        cwd=main_repo,
        capture_output=True,
        text=True,
        timeout=120,
        check=True,
    )
    try:
        write_sentinel_test(main_repo, "only_in_main_worktree", 1)
        linked_test = write_sentinel_test(linked_repo, "only_in_linked_worktree", 2)
        # Source older than any artifact the other worktree could have
        # built: cargo must not trust mtime alone across divergent trees.
        old = linked_test.stat().st_atime
        os.utime(linked_test, (old, old - 86_400))
        env = {
            "DECEPTICON_BUILD_SLOT": "",
            "CARGO_HOME": str(tmp_path / "cargo-home"),
        }

        def wrapper_test(repo: Path, pattern: str) -> subprocess.CompletedProcess[str]:
            full_env = dict(os.environ)
            full_env.pop("CARGO_TARGET_DIR", None)
            full_env.update(env)
            return subprocess.run(
                [str(WRAPPER), "test", "--test", "wt_sentinel", pattern],
                cwd=repo,
                env=full_env,
                capture_output=True,
                text=True,
                timeout=900,
                check=False,
            )

        main_run = wrapper_test(main_repo, "only_in_main")
        assert main_run.returncode == 0, main_run.stdout + main_run.stderr
        assert "only_in_main_worktree" in main_run.stdout

        linked_run = wrapper_test(linked_repo, "only_in_linked")
        assert linked_run.returncode == 0, linked_run.stdout + linked_run.stderr
        assert "only_in_linked_worktree" in linked_run.stdout
        assert "only_in_main_worktree" not in linked_run.stdout
    finally:
        subprocess.run(
            ["git", "worktree", "remove", "--force", str(linked_repo)],
            cwd=main_repo,
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
        )
