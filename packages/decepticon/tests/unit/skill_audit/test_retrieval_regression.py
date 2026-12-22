"""Offline skill-retrieval regression harness.

Scores fixture queries against the shipped skill corpus using only the
record's ``name``, ``description`` and ``when_to_use`` fields. No LLM, no
embeddings service, no network: ranking is deterministic with alphabetical
tie-breaking pinned by record id.
"""

from __future__ import annotations

import re
from pathlib import Path
from typing import Any

import pytest
import yaml

from decepticon.tools.skills_registry import SkillRecord, iter_skill_records

REPO_ROOT = Path(__file__).resolve().parents[5]
SKILLS_ROOT = REPO_ROOT / "packages" / "decepticon" / "decepticon" / "skills"
FIXTURES_PATH = Path(__file__).with_name("retrieval_fixtures.yaml")

_STOPWORDS = frozenset(
    {
        "a",
        "an",
        "and",
        "at",
        "by",
        "do",
        "for",
        "from",
        "how",
        "i",
        "in",
        "is",
        "my",
        "of",
        "on",
        "or",
        "the",
        "to",
        "use",
        "using",
        "via",
        "what",
        "with",
    }
)
_TOKEN = re.compile(r"[a-z0-9]+")


def _tokens(text: str) -> list[str]:
    out: list[str] = []
    for token in _TOKEN.findall(text.lower()):
        if len(token) < 2 or token in _STOPWORDS:
            continue
        out.append(token)
    return out


def _record_tokens(record: SkillRecord) -> tuple[set[str], set[str], set[str]]:
    name_tokens = set(_tokens(record.name.replace("-", " ").replace("_", " ")))
    name_tokens |= set(_tokens(record.slug.replace("-", " ").replace("_", " ")))
    when_tokens = set(_tokens(record.when_to_use))
    description_tokens = set(_tokens(record.description))
    return name_tokens, when_tokens, description_tokens


def _score_record(record: SkillRecord, query_tokens: list[str]) -> int:
    name_tokens, when_tokens, description_tokens = _record_tokens(record)
    score = 0
    for token in set(query_tokens):
        if token in name_tokens:
            score += 3
        if token in when_tokens:
            score += 2
        if token in description_tokens:
            score += 1
    return score


def rank_skills(query: str, records: list[SkillRecord]) -> list[SkillRecord]:
    """Rank records for ``query``, highest score first; ties by id."""
    query_tokens = _tokens(query)
    scored = [(_score_record(record, query_tokens), record) for record in records]
    hits = [(score, record) for score, record in scored if score > 0]
    hits.sort(key=lambda item: (-item[0], item[1].id))
    return [record for _score, record in hits]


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
        top3 = ranked_slugs[:3]
        top10 = ranked_slugs[:10]
        if expected in top3:
            top3_hits += 1
        else:
            top3_failures.append(
                f"query={query!r} expected={expected} actual_top3={top3} actual_top10={top10}"
            )
        if expected in top10:
            top10_hits += 1
        else:
            top10_failures.append(
                f"query={query!r} expected={expected} actual_top3={top3} actual_top10={top10}"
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
