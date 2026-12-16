"""Behavioral checks for protected-branch changelog generation."""

import importlib.util
from pathlib import Path

import pytest

SPEC = importlib.util.spec_from_file_location("changelog_sync", Path(__file__).with_name("sync.py"))
assert SPEC and SPEC.loader
sync = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(sync)


def row(number, merged="2026-12-16T12:00:00Z", title="Fix [scope]", labels=()):
    return {
        "number": number,
        "mergedAt": merged,
        "title": title,
        "url": f"https://github.com/BitterSecurity/Decepticon/pull/{number}",
        "labels": [{"name": label} for label in labels],
    }


def test_merge_order_preserves_history_and_is_idempotent():
    original = (
        "# History\n\n## [Unreleased]\n\n- Existing ([PR #10](url)).\n\n## [1.4.0]\nHistory.\n"
    )
    rows = [
        row(12, "2026-12-16T12:02:00Z"),
        row(11),
        row(11),
        row(10),
        row(9, "2026-12-15T07:45:51Z"),
    ]
    output, added = sync.generate(original, rows)
    assert added == [12, 11]
    assert output.index("[PR #12]") < output.index("[PR #11]") < output.index("[PR #10]")
    assert output.endswith("## [1.4.0]\nHistory.\n")
    assert sync.generate(output, rows) == (output, [])


def test_skips_labeled_and_unmerged_prs():
    output, added = sync.generate(
        "## [Unreleased]\n\n", [row(20, labels=("skip-changelog",)), row(21, merged=None)]
    )
    assert output == "## [Unreleased]\n\n"
    assert added == []


def test_rejects_malformed_heading_and_untrusted_url():
    with pytest.raises(ValueError, match="exactly one"):
        sync.generate("## [Unreleased]\n## [Unreleased]\n", [])
    invalid = row(30)
    invalid["url"] = "https://example.com/30"
    with pytest.raises(ValueError, match="unexpected PR URL"):
        sync.generate("## [Unreleased]\n", [invalid])


def test_normalizes_title_without_changing_existing_text():
    output, added = sync.generate(
        "## [Unreleased]\n\nold\n", [row(40, title="Fix  [scope]\n and  path")]
    )
    assert added == [40]
    assert "Fix  " not in output
    assert "\\[scope\\] and path" in output
    assert output.endswith("old\n")
