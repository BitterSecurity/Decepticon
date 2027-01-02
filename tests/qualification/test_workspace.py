"""Check Cargo package ownership without building independent projects."""

import json
import subprocess
import tomllib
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


def check_lock(lock: Path, members: set[tuple[str, str]]) -> None:
    """Check local package identities without resolving or fetching dependencies."""
    if lock.is_symlink() or not lock.is_file():
        raise ValueError(f"Missing or linked lockfile: {lock}")
    try:
        data = tomllib.loads(lock.read_text(encoding="utf-8"))
    except (UnicodeDecodeError, tomllib.TOMLDecodeError) as exc:
        raise ValueError(f"Invalid Cargo lockfile: {lock}") from exc
    packages = data.get("package")
    if not isinstance(packages, list):
        raise ValueError(f"Missing lockfile package list: {lock}")
    local = set()
    for package in packages:
        if not isinstance(package, dict) or not all(
            isinstance(package.get(key), str) and package[key] for key in ("name", "version")
        ):
            raise ValueError(f"Invalid lockfile package: {lock}")
        if "source" in package:
            continue
        identity = (package["name"], package["version"])
        if identity in local:
            raise ValueError(f"Duplicate local lockfile package: {lock}")
        local.add(identity)
    # Path dependencies can be local without being members of this workspace.
    if missing := members - local:
        raise ValueError(f"Missing lockfile workspace members in {lock}: {sorted(missing)}")


def check_layout(root: Path, manifests: set[Path], locks: set[Path]) -> None:
    roots: dict[Path, set[tuple[str, str]]] = {}
    # The agent keeps its existing independent lockfile during the source move.
    # Its Work graph inventory includes raw Cargo bytes, so workspace lock
    # consolidation needs a separate saved-Run compatibility qualification.
    agent = root / "crates/agent/Cargo.toml"
    product = {m for m in manifests if m.is_relative_to(root / "crates") and m != agent}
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
        packages = [p for p in data["packages"] if p["id"] in data["workspace_members"]]
        roots.setdefault(owner, set()).update((p["name"], p["version"]) for p in packages)
        members = {Path(p["manifest_path"]) for p in packages}
        if not members <= manifests:
            raise ValueError(f"Untracked member: {members - manifests}")
        if owner == root and members != product:
            raise ValueError(f"Product membership mismatch: {members ^ product}")
        if manifest in product and owner != root:
            raise ValueError(f"Detached product crate: {manifest}")
        if owner != root and (
            owner / "Cargo.toml" not in manifests
            or (owner.is_relative_to(root / "crates") and owner != agent.parent)
        ):
            raise ValueError(f"Invalid independent workspace: {owner}")
    expected = {owner / "Cargo.lock" for owner in roots}
    if root not in roots or expected != locks:
        raise ValueError(f"Workspace lockfile mismatch: {expected ^ locks}")
    for owner, identities in roots.items():
        check_lock(owner / "Cargo.lock", identities)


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

    def test_agent_is_the_only_independent_product_crate(self):
        root, manifests, locks = self.fixture()
        manifest = root / "crates/agent/Cargo.toml"
        manifest.parent.mkdir()
        manifest.write_text(
            '[workspace]\nresolver = "3"\n'
            '[package]\nname = "agent"\nversion = "0.1.0"\nedition = "2024"\n'
        )
        (manifest.parent / "src").mkdir()
        (manifest.parent / "src/lib.rs").touch()
        root_manifest = root / "Cargo.toml"
        root_manifest.write_text(
            root_manifest.read_text().replace(
                'exclude = ["tests"]', 'exclude = ["tests", "crates/agent"]'
            )
        )
        subprocess.run(
            ["cargo", "generate-lockfile", "--offline", "-q"],
            cwd=manifest.parent, check=True,
        )
        manifests.add(manifest)
        locks.add(manifest.parent / "Cargo.lock")
        check_layout(root, manifests, locks)

        outsider = root / "crates/other/Cargo.toml"
        outsider.parent.mkdir()
        outsider.write_text(
            '[workspace]\nresolver = "3"\n'
            '[package]\nname = "other"\nversion = "0.1.0"\nedition = "2024"\n'
        )
        (outsider.parent / "src").mkdir()
        (outsider.parent / "src/lib.rs").touch()
        root_manifest.write_text(
            root_manifest.read_text().replace(
                '"crates/agent"]', '"crates/agent", "crates/other"]'
            )
        )
        subprocess.run(
            ["cargo", "generate-lockfile", "--offline", "-q"],
            cwd=outsider.parent, check=True,
        )
        with self.assertRaisesRegex(ValueError, "Product membership mismatch"):
            check_layout(
                root,
                manifests | {outsider},
                locks | {outsider.parent / "Cargo.lock"},
            )

    def test_invalid_member_locks(self):
        root, manifests, locks = self.fixture()
        member = '[[package]]\nname = "sample"\nversion = "0.1.0"\n'
        for lock in sorted(locks):
            original = lock.read_bytes()
            for invalid in (
                "",
                "[[package]",
                "version = 4\n",
                "version = 4\npackage = [1]\n",
                "version = 4\n" + member.replace("sample", "other"),
                "version = 4\n" + member.replace("0.1.0", "0.2.0"),
                "version = 4\n" + member + 'source = "registry+https://example.invalid"\n',
                "version = 4\n" + member * 2,
            ):
                with self.subTest(lock=lock, invalid=invalid):
                    lock.write_text(invalid)
                    with self.assertRaisesRegex(ValueError, "lockfile"):
                        check_layout(root, manifests, locks)
                    self.assertEqual(lock.read_text(), invalid)
            lock.write_bytes(original)
        check_layout(root, manifests, locks)

    def test_nonmember_path_dependency(self):
        root, manifests, locks = self.fixture()
        dependency = root / "tests/example/Cargo.toml"
        dependency.write_text(dependency.read_text().replace("sample", "helper"))
        product = root / "crates/example/Cargo.toml"
        with product.open("a") as manifest:
            manifest.write('[dependencies]\nhelper = { path = "../../tests/example" }\n')
        for directory in (root, dependency.parent):
            subprocess.run(
                ["cargo", "generate-lockfile", "--offline", "-q"], cwd=directory, check=True
            )
        check_layout(root, manifests, locks)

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

    def test_backup_binaries_belong_to_root_workspace(self):
        root = Path(__file__).resolve().parents[2]
        metadata = json.loads(
            subprocess.check_output(
                [
                    "cargo",
                    "metadata",
                    "--offline",
                    "--locked",
                    "--no-deps",
                    "--format-version",
                    "1",
                ],
                cwd=root,
            )
        )
        binaries = {
            target["name"]
            for package in metadata["packages"]
            if Path(package["manifest_path"]) == root / "crates/backup/Cargo.toml"
            for target in package["targets"]
            if "bin" in target["kind"]
        }
        self.assertLessEqual({"workspace_backup", "quantum_checkpoint_backup"}, binaries)

    def test_repository(self):
        root = Path(__file__).resolve().parents[2]
        check_layout(root, *inventory(root))


if __name__ == "__main__":
    unittest.main()
