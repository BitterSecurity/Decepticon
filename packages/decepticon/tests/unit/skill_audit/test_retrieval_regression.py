"""Offline skill-retrieval regression harness.

Scores fixture queries against the shipped skill corpus using only the
record's ``name``, ``description`` and ``when_to_use`` fields. No LLM, no
embeddings service, no network: ranking is deterministic with alphabetical
tie-breaking pinned by record id.
"""

from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest
import yaml

from decepticon.tools.skills_registry import SkillRecord, iter_skill_records, rank_skill_records

REPO_ROOT = Path(__file__).resolve().parents[5]
SKILLS_ROOT = REPO_ROOT / "packages" / "decepticon" / "decepticon" / "skills"
FIXTURES_PATH = Path(__file__).with_name("retrieval_fixtures.yaml")

# The scorer lives in production code (decepticon.tools.skills_registry)
# so this harness exercises a shared offline ranking path. The shipped
# /v1/skills:find path (Neo4jBackend.find_skill) additionally searches body
# text lexically and fuses optional semantic retrieval; those legs need a
# live Neo4j/embedding stack and stay covered by the skillogy server tests.
rank_skills = rank_skill_records


def _load_fixtures() -> list[dict[str, Any]]:
    data = yaml.safe_load(FIXTURES_PATH.read_text(encoding="utf-8"))
    assert isinstance(data, dict) and isinstance(data.get("queries"), list)
    return data["queries"]


def test_retrieval_regression() -> None:
    records = list(iter_skill_records(SKILLS_ROOT))
    assert records, f"no skills found under {SKILLS_ROOT}"
    fixtures = _load_fixtures()
    assert len(fixtures) >= 30, "fixture set must keep at least 30 queries"

    corpus_slugs = {record.slug for record in records}
    top3_hits = 0
    top10_hits = 0
    top3_failures: list[str] = []
    top10_failures: list[str] = []

    for fixture in fixtures:
        query = str(fixture["query"])
        expected = str(fixture["expected"])
        assert expected in corpus_slugs, (
            f"fixture expects missing skill slug {expected!r} for query {query!r}"
        )
        ranked = rank_skills(query, records)
        ranked_slugs = [record.slug for record in ranked]
        expected_id = fixture.get("expected_id")
        if expected_id:
            # Duplicate-slug fixtures pin the canonical record id so the
            # wrong variant cannot count as a hit (e.g. ssti/ssrf/xxe exist
            # under both standard/analyst and standard/exploit/web).
            assert expected_id in {record.id for record in records}, (
                f"fixture expects missing skill id {expected_id!r} for query {query!r}"
            )
            ranked_targets = [record.id for record in ranked]
            target = str(expected_id)
        else:
            ranked_targets = ranked_slugs
            target = expected
        top3 = ranked_targets[:3]
        top10 = ranked_targets[:10]
        if target in top3:
            top3_hits += 1
        else:
            top3_failures.append(
                f"query={query!r} expected={target} actual_top3={top3} actual_top10={top10}"
            )
        if target in top10:
            top10_hits += 1
        else:
            top10_failures.append(
                f"query={query!r} expected={target} actual_top3={top3} actual_top10={top10}"
            )

    total = len(fixtures)
    assert top10_hits == total, f"{top10_failures=}\ntop3_failures={top3_failures}"
    assert top3_hits / total >= 0.80, f"top-3 hit rate {top3_hits}/{total} below 80%\n" + "\n".join(
        top3_failures
    )


def test_ranking_is_deterministic_with_pinned_tie_break() -> None:
    records = [
        SkillRecord(
            id="/skills/b/SKILL.md", slug="b", name="shared", description="", source="/skills/"
        ),
        SkillRecord(
            id="/skills/a/SKILL.md", slug="a", name="shared", description="", source="/skills/"
        ),
    ]
    first = [record.slug for record in rank_skills("shared", records)]
    second = [record.slug for record in rank_skills("shared", records)]
    assert first == second == ["a", "b"]


def test_scoring_ignores_body_text() -> None:
    record = SkillRecord(
        id="/skills/x/SKILL.md",
        slug="x",
        name="alpha",
        description="",
        source="/skills/",
        when_to_use="",
    )
    assert rank_skills("alpha", [record]) == [record]
    assert rank_skills("body only keyword", [record]) == []


if __name__ == "__main__":
    pytest.main([__file__, "-q"])
