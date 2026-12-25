"""Shared offline skill ranking for Skillogy find_skill and the filesystem registry.

The Skillogy server image ships this package without ``decepticon.tools``,
so the scorer lives here. ``find_skill`` reorders its candidate hits with
this ranker. The filesystem ``resolve_skill`` fallback uses the same scores.
"""

from __future__ import annotations

import re
from collections.abc import Iterable, Mapping
from typing import Any, Protocol

_RANK_STOPWORDS = frozenset(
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
_RANK_TOKEN = re.compile(r"[a-z0-9]+")


class RankableSkill(Protocol):
    id: str
    slug: str
    name: str
    description: str
    when_to_use: str


def _rank_tokens(text: str) -> list[str]:
    return [
        token
        for token in _RANK_TOKEN.findall(text.lower())
        if len(token) >= 2 and token not in _RANK_STOPWORDS
    ]


def rank_skill_records(query: str, records: Iterable[RankableSkill]) -> list[RankableSkill]:
    """Rank skills for a free-text query, offline and deterministic.

    Field-weighted lexical scoring over ``name``/``slug`` (weight 3),
    ``when_to_use`` triggers (2), and ``description`` (1). Ties break by
    record id. Records with no overlapping token are omitted.
    """

    query_token_set = set(_rank_tokens(query))

    def score(record: RankableSkill) -> int:
        name_tokens = set(_rank_tokens(record.name.replace("-", " ").replace("_", " ")))
        name_tokens |= set(_rank_tokens(record.slug.replace("-", " ").replace("_", " ")))
        when_tokens = set(_rank_tokens(record.when_to_use))
        description_tokens = set(_rank_tokens(record.description))
        total = 0
        for token in query_token_set:
            if token in name_tokens:
                total += 3
            if token in when_tokens:
                total += 2
            if token in description_tokens:
                total += 1
        return total

    scored = [(score(record), record) for record in records]
    hits = [(value, record) for value, record in scored if value > 0]
    hits.sort(key=lambda item: (-item[0], item[1].id))
    return [record for _value, record in hits]


class _HitRecord:
    __slots__ = ("id", "slug", "name", "description", "when_to_use")

    def __init__(self, hit: Mapping[str, Any]) -> None:
        path = str(hit.get("path") or "")
        self.id = path
        self.slug = path.rstrip("/").rsplit("/", 2)[-2] if path.endswith("/SKILL.md") else path
        self.name = str(hit.get("name") or "")
        self.description = str(hit.get("description") or "")
        self.when_to_use = str(hit.get("when_to_use") or "")


def _public_hit(hit: Mapping[str, Any]) -> dict[str, Any]:
    public = dict(hit)
    public.pop("when_to_use", None)
    return public


def rerank_find_hits(query: str, hits: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Reorder find_skill hits with the shared ranker.

    Hits the ranker scores stay ahead of hits it cannot score, and those
    unscored hits keep their incoming order so a semantic-only match is
    not dropped. ``when_to_use`` is used for scoring and omitted from the
    returned hit.
    """

    records = [_HitRecord(hit) for hit in hits]
    by_path = {record.id: hit for record, hit in zip(records, hits, strict=True)}
    ranked_ids = [record.id for record in rank_skill_records(query, records)]
    ordered = [_public_hit(by_path[path]) for path in ranked_ids]
    seen = set(ranked_ids)
    ordered.extend(_public_hit(hit) for hit in hits if str(hit.get("path") or "") not in seen)
    return ordered
