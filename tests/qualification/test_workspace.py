"""Check Cargo package ownership without building independent projects."""

import json
import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory


def inventory(root: Path) -> tuple[set[Path], set[Path]]:
    paths = subprocess.check_output(
        ["git", "ls-files", "-z", "--", "*Cargo.toml", "*Cargo.lock"], cwd=root
    )
    tracked = {root / path.decode() for path in paths.split(b"\0") if path}
    return {p for p in tracked if p.name == "Cargo.toml"}, {
        p for p in tracked if p.name == "Cargo.lock"
    }


def check_layout(root: Path, manifests: set[Path], locks: set[Path]) -> None:
    roots = set()
    product = {m for m in manifests if m.is_relative_to(root / "crates")}
    for manifest in sorted(manifests):
        if manifest.is_symlink() or not manifest.is_file():
            raise ValueError(f"Missing or linked manifest: {manifest}")
        data = json.loads(
            subprocess.check_output(
                [
                    "cargo",
                    "metadata",
                    "--format-version",
                    "1",
                    "--offline",
                    "--locked",
                    "--no-deps",
                    "--manifest-path",
                    str(manifest),
                ],
                cwd=root,
            )
        )
        owner = Path(data["workspace_root"])
        roots.add(owner)
        members = {
            Path(p["manifest_path"])
            for p in data["packages"]
            if p["id"] in data["workspace_members"]
        }
        if not members <= manifests:
            raise ValueError(f"Untracked member: {members - manifests}")
        if owner == root and members != product:
            raise ValueError(f"Product membership mismatch: {members ^ product}")
        if manifest in product and owner != root:
            raise ValueError(f"Detached product crate: {manifest}")
        if owner != root and (
            owner / "Cargo.toml" not in manifests or owner.is_relative_to(root / "crates")
        ):
            raise ValueError(f"Invalid independent workspace: {owner}")
    expected = {owner / "Cargo.lock" for owner in roots}
    if root not in roots or expected != locks:
        raise ValueError(f"Workspace lockfile mismatch: {expected ^ locks}")
    for lock in locks:
        if lock.is_symlink() or not lock.is_file():
            raise ValueError(f"Missing or linked lockfile: {lock}")


class WorkspaceLayout(unittest.TestCase):
    def fixture(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        root = Path(folder.name).resolve()
        (root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/example"]\nexclude = ["tests"]\nresolver = "3"\n'
        )
        for directory in ("crates/example", "tests/example"):
            path = root / directory
            (path / "src").mkdir(parents=True)
            (path / "src/lib.rs").touch()
            (path / "Cargo.toml").write_text(
                '[package]\nname = "sample"\nversion = "0.1.0"\nedition = "2024"\n'
            )
        for directory in (root, root / "tests/example"):
            subprocess.run(
                ["cargo", "generate-lockfile", "--offline", "-q"], cwd=directory, check=True
            )
        return root, set(root.rglob("Cargo.toml")), set(root.rglob("Cargo.lock"))

    def test_independent_and_product_locks(self):
        root, manifests, locks = self.fixture()
        check_layout(root, manifests, locks)
        for broken in (
            locks - {root / "tests/example/Cargo.lock"},
            locks | {root / "crates/example/Cargo.lock"},
        ):
            with self.assertRaisesRegex(ValueError, "lockfile mismatch"):
                check_layout(root, manifests, broken)

    def test_detached_product(self):
        root, manifests, locks = self.fixture()
        path = root / "crates/other/Cargo.toml"
        path.parent.mkdir()
        path.write_text('[workspace]\nresolver = "3"\n')
        with self.assertRaisesRegex(ValueError, "membership mismatch"):
            check_layout(root, manifests | {path}, locks)

    def test_unintended_member(self):
        root, manifests, locks = self.fixture()
        (root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/example", "tests/example"]\nresolver = "3"\n'
        )
        p = root / "tests/example/Cargo.toml"
        p.write_text(p.read_text().replace("sample", "fixture"))
        with self.assertRaisesRegex(ValueError, "membership mismatch"):
            check_layout(root, manifests, locks)

    def test_repository(self):
        root = Path(__file__).resolve().parents[2]
        check_layout(root, *inventory(root))


if __name__ == "__main__":
    unittest.main()
