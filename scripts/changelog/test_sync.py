"""Behavioral checks for protected-branch changelog generation."""

import importlib.util
import json
import sys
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
        "headRefName": "feature/example",
    }


def test_before_qualification_requires_clean_history(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    history = tmp_path / "CHANGELOG.md"
    original = "## [Unreleased]\n\n- Proposed work ([PR #2](url)).\n"
    history.write_text(original)
    source = tmp_path / "merged.json"
    monkeypatch.setattr(sync, "__file__", str(tmp_path / "scripts/changelog/sync.py"))
    args = ["sync.py", "--input", str(source)]
    for pending in ([row(2)], [row(3)]):
        source.write_text(json.dumps(pending))
        monkeypatch.setattr(sys, "argv", [*args, "--check"])
        sync.main()
        monkeypatch.setattr(sys, "argv", [*args, "--require-current"])
        with pytest.raises(SystemExit, match="before qualifying"):
            sync.main()
        assert history.read_text() == original
    monkeypatch.setattr(sys, "argv", args)
    sync.main()
    assert "[PR #3]" in history.read_text()
    monkeypatch.setattr(sys, "argv", [*args, "--require-current"])
    sync.main()


def test_merged_prs_fetches_every_page_and_preserves_metadata(monkeypatch):
    monkeypatch.setattr(sync, "PAGE_SIZE", 2)
    pages = [
        [row(1), row(2, merged=None)],
        [row(3, labels=("skip-changelog",)), row(4)],
        [row(5)],
    ]
    calls = []

    def fake_check_output(command, *, text):
        assert text is True
        calls.append(command)
        page = len(calls)
        assert f"page={page}" in command[2]
        return json.dumps(
            [
                {
                    "number": item["number"],
                    "title": item["title"],
                    "merged_at": item["mergedAt"],
                    "html_url": item["url"],
                    "labels": item["labels"],
                    "head": {"ref": item["headRefName"]},
                }
                for item in pages[page - 1]
            ]
        )

    monkeypatch.setattr(sync.subprocess, "check_output", fake_check_output)
    assert sync.merged_prs("BitterSecurity/Decepticon") == [
        row(1),
        row(3, labels=("skip-changelog",)),
        row(4),
        row(5),
    ]
    assert len(calls) == 3


def test_merged_prs_rejects_malformed_page(monkeypatch):
    monkeypatch.setattr(
        sync.subprocess, "check_output", lambda _command, *, text: json.dumps({"error": "partial"})
    )
    with pytest.raises(ValueError, match="invalid PR page 1"):
        sync.merged_prs("BitterSecurity/Decepticon")


def test_merged_prs_rejects_repeated_page_rows(monkeypatch):
    monkeypatch.setattr(sync, "PAGE_SIZE", 1)
    item = row(99)
    wire = json.dumps(
        [
            {
                "number": item["number"],
                "title": item["title"],
                "merged_at": item["mergedAt"],
                "html_url": item["url"],
                "labels": item["labels"],
                "head": {"ref": item["headRefName"]},
            }
        ]
    )
    monkeypatch.setattr(sync.subprocess, "check_output", lambda _command, *, text: wire)
    with pytest.raises(ValueError, match="duplicate or invalid PR number on page 2"):
        sync.merged_prs("BitterSecurity/Decepticon")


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
    output, added, corrected = sync.generate(original, rows)
    assert added == [12, 11]
    assert corrected == []
    assert output.index("[PR #12]") < output.index("[PR #11]") < output.index("[PR #10]")
    assert output.endswith("## [1.4.0]\nHistory.\n")
    assert sync.generate(output, rows) == (output, [], [])


def test_skips_labeled_and_unmerged_prs():
    output, added, corrected = sync.generate(
        "## [Unreleased]\n\n", [row(20, labels=("skip-changelog",)), row(21, merged=None)]
    )
    assert output == "## [Unreleased]\n\n"
    assert added == []
    assert corrected == []


def test_unlabeled_mechanical_sync_does_not_generate_another_sync_entry():
    changes = sync.generate(
        "## [Unreleased]\n\n",
        [
            row(70, title="docs(changelog): sync Windows work path changes"),
            row(71, title="docs(changelog): explain release policy"),
        ],
    )
    assert changes.added == [71]
    assert "[PR #70]" not in changes.text
    assert "[PR #71]" in changes.text


def test_sync_record_converges_without_premature_merge_claim():
    old_sync = row(70, title="docs(changelog): sync previous changes")
    new_sync = row(72, title="docs(changelog): sync current changes", merged=None)
    original = (
        "## [Unreleased]\n\n"
        "- Proposed previous sync ([PR #70](https://github.com/BitterSecurity/Decepticon/pull/70)).\n"
        "- Changelog sync review for this batch ([PR #72](https://github.com/BitterSecurity/Decepticon/pull/72)).\n"
    )
    changes = sync.generate(original, [old_sync, new_sync])
    assert changes.added == []
    assert changes.corrected == [70]
    assert "- Merged previous sync" in changes.text
    assert "- Changelog sync review for this batch" in changes.text
    assert sync.generate(changes.text, [old_sync, row(72, title=new_sync["title"])]) == (
        changes.text,
        [],
        [],
    )


def test_existing_proposed_sync_is_not_silently_ignored():
    original = (
        "## [Unreleased]\n\n"
        "- Proposed sync ([PR #80](https://github.com/BitterSecurity/Decepticon/pull/80)).\n"
    )
    changes = sync.generate(original, [row(80, title="docs(changelog): sync statuses")])
    assert changes.corrected == [80]
    assert changes.text == original.replace("- Proposed ", "- Merged ")


def test_missing_future_sync_gets_status_neutral_review_record():
    original = "## [Unreleased]\n\n"
    changes = sync.generate(original, [row(2092, title="docs(changelog): sync current statuses")])
    assert changes.added == [2092]
    assert changes.corrected == []
    assert "- Changelog sync review: docs\\(changelog\\): sync current statuses " in changes.text
    assert "[PR #2092]" in changes.text
    assert sync.generate(
        changes.text, [row(2092, title="docs(changelog): sync current statuses")]
    ) == (changes.text, [], [])


def test_rejects_malformed_heading_and_untrusted_url():
    with pytest.raises(ValueError, match="exactly one"):
        sync.generate("## [Unreleased]\n## [Unreleased]\n", [])
    invalid = row(30)
    invalid["url"] = "https://example.com/30"
    with pytest.raises(ValueError, match="unexpected PR URL"):
        sync.generate("## [Unreleased]\n", [invalid])


def test_normalizes_title_without_changing_existing_text():
    output, added, corrected = sync.generate(
        "## [Unreleased]\n\nold\n", [row(40, title="Fix  [scope]\n and  path")]
    )
    assert added == [40]
    assert corrected == []
    assert "Fix  " not in output
    assert "\\[scope\\] and path" in output
    assert output.endswith("old\n")


def test_architecture_inventory_pr_keeps_its_historical_title():
    changes = sync.generate(
        "## [Unreleased]\n\n",
        [row(1845, title="docs(architecture): record the A1 system map")],
    )
    assert changes.added == [1845]
    assert changes.text == (
        "## [Unreleased]\n\n"
        "- docs\\(architecture\\): record the A1 system map "
        "([PR #1845](https://github.com/BitterSecurity/Decepticon/pull/1845)).\n"
    )


def test_corrects_only_merged_unreleased_proposals_and_preserves_exact_history():
    original = (
        "# History\n\n## [Unreleased]\n\n"
        "- Proposed old work ([PR #50](https://github.com/BitterSecurity/Decepticon/pull/50)): detail.\n"
        "- Proposed still open ([PR #51](https://github.com/BitterSecurity/Decepticon/pull/51)).\n"
        "- Proposed excluded ([PR #52](https://github.com/BitterSecurity/Decepticon/pull/52)).\n"
        "\n## [1.4.0]\n"
        "- Proposed released ([PR #53](https://github.com/BitterSecurity/Decepticon/pull/53)).\n"
    )
    rows = [
        row(50, merged="2026-12-01T12:00:00Z"),
        row(51, merged=None),
        row(52, labels=("skip-changelog",)),
        row(53),
    ]
    changes = sync.generate(original, rows)
    assert changes.added == []
    assert changes.corrected == [50]
    assert changes.text == original.replace("- Proposed old work ", "- Merged old work ")
    assert changes.text.count("[PR #50]") == 1
    assert sync.generate(changes.text, rows) == (changes.text, [], [])


def test_corrects_existing_entry_without_adding_it_twice():
    original = (
        "## [Unreleased]\n\n"
        "- Proposed current work ([PR #60](https://github.com/BitterSecurity/Decepticon/pull/60)).\n"
    )
    changes = sync.generate(original, [row(60)])
    assert changes.added == []
    assert changes.corrected == [60]
    assert changes.text == original.replace("- Proposed ", "- Merged ")


def test_repository_keeps_one_root_changelog() -> None:
    root = Path(__file__).resolve().parents[2]
    histories = sorted(path.name for path in root.iterdir() if "gelog" in path.name.lower())
    assert histories == ["CHANGELOG.md"]


def test_automatic_publisher_merge_does_not_require_another_sync():
    automatic = row(2500, title="docs(changelog): sync generated entries")
    automatic["headRefName"] = sync.AUTOMATION_BRANCH
    ordinary = row(2501, title="fix: actual user-visible change")
    result = sync.generate("## [Unreleased]\n\n", [automatic, ordinary])
    assert result.added == [2501]
    assert "PR #2500" not in result.text
    assert sync.generate(result.text, [automatic, ordinary]).text == result.text
