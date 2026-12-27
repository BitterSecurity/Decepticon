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


def _token_score(query_token_set: set[str], record: RankableSkill) -> int:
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


def rank_skill_records(query: str, records: Iterable[RankableSkill]) -> list[RankableSkill]:
    """Rank skills for a free-text query, offline and deterministic.

    Field-weighted lexical scoring over ``name``/``slug`` (weight 3),
    ``when_to_use`` triggers (2), and ``description`` (1). Ties break by
    record id. Records with no overlapping token are omitted.
    """

    query_token_set = set(_rank_tokens(query))

    def score(record: RankableSkill) -> int:
        return _token_score(query_token_set, record)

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


# Incoming-rank bonus fused with the token score: rank 0 contributes 4
# points, decaying as 4/(rank+1). A lower hit sharing one generic word
# in its description (1 point) therefore cannot overtake the best
# incoming (semantic/RRF) hit, while a strong multi-token match still
# can; swapping adjacent ranks needs a token margin above 2. Ties keep
# the incoming order.
_INCOMING_BONUS = 4.0


def rerank_find_hits(query: str, hits: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Refine find_skill hit order with the shared token scorer.

    The token score is one more input to the incoming (hybrid/RRF)
    ordering, not a replacement for it: hits are sorted by
    ``token_score + incoming bonus``, ties by incoming rank. A hit the
    scorer cannot score (e.g. found only via body text, which the hit
    payload does not carry) keeps its incoming position unless a strong
    token match elsewhere overtakes it. ``when_to_use`` is used for
    scoring and omitted from the returned hit.
    """

    query_token_set = set(_rank_tokens(query))
    scored = [
        (_token_score(query_token_set, record) + _INCOMING_BONUS / (index + 1), index, hit)
        for index, (record, hit) in enumerate(
            zip((_HitRecord(hit) for hit in hits), hits, strict=True)
        )
    ]
    scored.sort(key=lambda item: (-item[0], item[1]))
    return [_public_hit(hit) for _score, _index, hit in scored]
