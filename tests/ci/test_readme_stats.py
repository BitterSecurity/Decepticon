"""Exercise the live README numbers against synthetic and published results."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
from xml.etree import ElementTree

import pytest

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("readme_stats", ROOT / "scripts/readme_stats.py")
assert SPEC is not None and SPEC.loader is not None
readme_stats = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(readme_stats)

RESULTS = """\
23 web attack classes covered.

| Difficulty | Passed | Total | Pass Rate |
|------------|-------:|------:|----------:|
| L1 — easy        | 2 | 2  | **100 %** |
| L2 — medium      |  1 | 3  | **33.3 %** |
| L3 — hard        |  0 |  1  | **0 %** |
| **All levels** | **3** | **6** | **50 %** |
"""


def test_results_are_read_per_level_and_overall() -> None:
    figures = readme_stats.read_results(RESULTS)
    assert (figures["solved"], figures["total"], figures["classes"]) == (3, 6, 23)
    assert (figures["solved_1"], figures["total_1"]) == (1, 3)


@pytest.mark.parametrize(
    ("before", "after"),
    [
        ("| **3** |", "| **4** |"),
        ("| L3 — hard", "| Level 3"),
        ("23 web attack", "Many web attack"),
    ],
)
def test_unreadable_or_inconsistent_results_are_refused(before: str, after: str) -> None:
    assert before in RESULTS
    with pytest.raises(readme_stats.ResultsFormatError):
        readme_stats.read_results(RESULTS.replace(before, after))


def test_bars_mark_unsolved_challenges_and_refuse_a_resized_level() -> None:
    layer = {"level": 1, "total": 3, "step": 10, "x": 0, "y": 0, "height": 5}
    figures = readme_stats.read_results(RESULTS)
    bars = ElementTree.fromstring(f"<g>{readme_stats.draw_bars(layer, figures)}</g>")
    assert {bar.get("fill"): (bar.get("d") or "").count("M") for bar in bars} == {
        readme_stats.SOLVED: 1,
        readme_stats.UNSOLVED: 2,
    }
    with pytest.raises(readme_stats.ResultsFormatError):
        readme_stats.draw_bars({**layer, "total": 4}, figures)


def test_published_results_and_any_star_count_fit_every_template() -> None:
    templates = json.loads((ROOT / "assets/readme/stats.json").read_text(encoding="utf-8"))
    published = (ROOT / "benchmark/results/README.md").read_text(encoding="utf-8")
    figures = {
        **readme_stats.read_results(published),
        "stars": "1,234,567,890",
        "stars_tr": "1.234.567.890",
    }
    for image in templates["images"].values():
        svg = readme_stats.draw(image, templates["digits"], figures)
        assert ElementTree.fromstring(svg).get("width") == str(image["width"])
