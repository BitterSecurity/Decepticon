"""Check that the repository layout map distinguishes current from proposed paths."""

import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ROADMAP = ROOT / "docs/architecture/repository-layout/roadmap.md"


def layout_entries(document: str) -> tuple[dict[Path, bool], set[Path]]:
    """Read the target map without treating proposed ownership as shipped code."""
    marker = "## Target map\n"
    if document.count(marker) != 1:
        raise ValueError("Expected one target map section")
    section = document.split(marker, 1)[1].split("## ", 1)[0]
    if section.count("```text\n") != 1:
        raise ValueError("Expected one text tree in the target map")
    body = section.split("```text\n", 1)[1]
    if "```" not in body:
        raise ValueError("Unclosed text tree in the target map")
    tree = body.split("```", 1)[0]
    current: dict[Path, bool] = {}
    proposed: set[Path] = set()
    ancestors: list[tuple[str, bool, bool]] = []
    for line in tree.splitlines():
        if not line.strip():
            continue
        if "\t" in line:
            raise ValueError(f"Tab in target map: {line}")
        spaces = len(line) - len(line.lstrip(" "))
        if spaces % 2:
            raise ValueError(f"Invalid tree indentation: {line}")
        depth = spaces // 2
        if depth > len(ancestors):
            raise ValueError(f"Missing parent in target map: {line}")
        fields = line.strip().split()
        name = fields[0]
        if (
            name.startswith("/")
            or "//" in name
            or any(part in ("", ".", "..") for part in name.rstrip("/").split("/"))
        ):
            raise ValueError(f"Invalid target map path: {name}")
        if depth and not ancestors[depth - 1][1]:
            raise ValueError(f"File has child in target map: {line}")
        is_proposed = len(fields) > 1 and fields[1] == "proposed"
        if depth and ancestors[depth - 1][2] and not is_proposed:
            raise ValueError(f"Proposed parent has current child: {line}")
        path = Path(*(part for part, _, _ in ancestors[:depth]), name)
        if path in current or path in proposed:
            raise ValueError(f"Duplicate target map path: {path}")
        ancestors = ancestors[:depth] + [(name, name.endswith("/"), is_proposed)]
        if is_proposed:
            proposed.add(path)
        else:
            current[path] = name.endswith("/")
    if not current:
        raise ValueError("Target map has no current entries")
    for path in current:
        if any(parent in proposed for parent in path.parents):
            raise ValueError(f"Current path under a proposed path: {path}")
    for path in current.keys() | proposed:
        if any(parent in current and not current[parent] for parent in path.parents):
            raise ValueError(f"Path under a current file: {path}")
    return current, proposed


class RepositoryLayout(unittest.TestCase):
    def test_map_parser_keeps_current_and_proposed_separate(self):
        document = (
            "## Target map\n```text\ncrates/\n"
            "  agent/ proposed\n  proposed-data.rs current\n"
            "  backup/src/ current\n    lib.rs current\n```\n## Next\n"
        )
        current, proposed = layout_entries(document)
        self.assertEqual(
            current,
            {
                Path("crates"): True,
                Path("crates/proposed-data.rs"): False,
                Path("crates/backup/src"): True,
                Path("crates/backup/src/lib.rs"): False,
            },
        )
        self.assertEqual(proposed, {Path("crates/agent")})

    def test_rejects_ambiguous_tree_structure(self):
        for tree in (
            "crates/\n  child.rs current\n    nested.rs current\n",
            "crates/\n  child.rs current\n  child.rs current\n",
            "crates/\n    child.rs current\n",
            "crates/\n\tchild.rs current\n",
            "crates/\n  planned/ proposed\n    child.rs current\n",
            "crates/\n  planned/ proposed\n  planned/child.rs current\n",
            "crates/\n  child.rs current\n  child.rs/nested.rs current\n",
            "crates/\n  nested// current\n",
        ):
            with self.subTest(tree=tree):
                with self.assertRaises(ValueError):
                    layout_entries(f"## Target map\n```text\n{tree}```\n")

    def test_current_paths_exist_with_the_documented_kind(self):
        current, _ = layout_entries(ROADMAP.read_text(encoding="utf-8"))
        for path, is_directory in sorted(current.items()):
            with self.subTest(path=path):
                actual = ROOT / path
                self.assertTrue(actual.exists(), f"Current path is missing: {path}")
                self.assertEqual(actual.is_dir(), is_directory, f"Wrong path kind: {path}")


if __name__ == "__main__":
    unittest.main()
