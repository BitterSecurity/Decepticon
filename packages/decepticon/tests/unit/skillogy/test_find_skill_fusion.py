"""Unit tests for the reciprocal-rank fusion in hybrid find_skill (ADR-0011).

``_rrf_fuse`` is the pure-Python core of hybrid retrieval — it merges the
lexical and semantic ranked legs without touching Neo4j, so we can pin its
behaviour deterministically. The cypher legs themselves are covered by live
verification against a running graph.
"""

from __future__ import annotations

from typing import Any

from decepticon.skillogy.server.neo4j_backend import Neo4jBackend


def _rec(name: str, path: str, **extra: Any) -> dict[str, Any]:
    return {
        "name": name,
        "path": path,
        "subdomain": "web",
        "description": f"desc {name}",
        "matched_mitre": [],
        "matched_tags": [],
        **extra,
    }


def test_found_by_both_legs_outranks_single_leg() -> None:
    # "shared" is rank-2 in lexical and rank-1 in semantic → highest fused.
    lexical = [_rec("a", "/a"), _rec("shared", "/shared")]
    semantic = [_rec("shared", "/shared", score=0.9), _rec("b", "/b", score=0.5)]
    out = Neo4jBackend._rrf_fuse(lexical, semantic, limit=10)
    assert out[0]["path"] == "/shared"
    assert {r["path"] for r in out} == {"/a", "/shared", "/b"}


def test_score_field_stripped() -> None:
    semantic = [_rec("s", "/s", score=0.9)]
    out = Neo4jBackend._rrf_fuse([], semantic, limit=10)
    assert out == [_rec("s", "/s", matched_by=["semantic"])]
    assert "score" not in out[0]


def test_matched_by_reports_both_legs() -> None:
    # The agent's only signal for match strength: a hit found by both legs
    # must say so, and a single-leg hit must not claim the other leg.
    lexical = [_rec("shared", "/shared"), _rec("lex-only", "/l")]
    semantic = [_rec("shared", "/shared", score=0.9), _rec("sem-only", "/s", score=0.4)]
    by_path = {
        r["path"]: r["matched_by"] for r in Neo4jBackend._rrf_fuse(lexical, semantic, limit=10)
    }
    assert by_path["/shared"] == ["lexical", "semantic"]
    assert by_path["/l"] == ["lexical"]
    assert by_path["/s"] == ["semantic"]


def test_respects_limit() -> None:
    lexical = [_rec(f"n{i}", f"/n{i}") for i in range(5)]
    out = Neo4jBackend._rrf_fuse(lexical, [], limit=3)
    assert len(out) == 3
    # lexical order preserved when there is no semantic leg
    assert [r["path"] for r in out] == ["/n0", "/n1", "/n2"]


def test_deterministic_tiebreak_by_name() -> None:
    # Two skills each found once at the same rank → equal score, name breaks tie.
    lexical = [_rec("zebra", "/z")]
    semantic = [_rec("apple", "/a", score=0.9)]
    out = Neo4jBackend._rrf_fuse(lexical, semantic, limit=10)
    assert [r["name"] for r in out] == ["apple", "zebra"]


def test_empty_both_legs() -> None:
    assert Neo4jBackend._rrf_fuse([], [], limit=10) == []


def test_find_skill_reranks_lexical_hits_with_the_shared_ranker(monkeypatch) -> None:
    """Default find_skill selection follows the shared ranker, not BM25 order."""
    from decepticon.skillogy import embeddings
    from decepticon.skillogy.ranking import rank_skill_records
    from decepticon.tools.skills_registry import SkillRecord

    be = Neo4jBackend.__new__(Neo4jBackend)
    analyst = {
        "name": "ssrf",
        "path": "/skills/standard/analyst/ssrf/SKILL.md",
        "subdomain": "web",
        "description": "Hunt SSRF through taint analysis.",
        "when_to_use": "ssrf taint url http client",
    }
    exploit = {
        "name": "exploit-ssrf",
        "path": "/skills/standard/exploit/web/ssrf/SKILL.md",
        "subdomain": "web",
        "description": "Exploit server-side URL fetching.",
        "when_to_use": "ssrf url fetch cloud metadata imds gopher dns rebinding",
    }
    # Incoming lexical order puts the analyst skill first.
    monkeypatch.setattr(
        Neo4jBackend, "_find_lexical", lambda *a, **k: [dict(analyst), dict(exploit)]
    )
    monkeypatch.setattr(embeddings, "embed_text", lambda query: None)

    query = "ssrf url fetch cloud metadata"
    hits = be.find_skill(query=query, limit=2)

    ranked = rank_skill_records(
        query,
        [
            SkillRecord(
                id=analyst["path"],
                slug="ssrf",
                name=analyst["name"],
                description=analyst["description"],
                source="",
                when_to_use=analyst["when_to_use"],
            ),
            SkillRecord(
                id=exploit["path"],
                slug="ssrf",
                name=exploit["name"],
                description=exploit["description"],
                source="",
                when_to_use=exploit["when_to_use"],
            ),
        ],
    )
    assert [record.id for record in ranked][0] == exploit["path"]
    assert [hit["path"] for hit in hits] == [record.id for record in ranked]
    assert hits[0]["path"] != analyst["path"]
    assert all("when_to_use" not in hit for hit in hits)
    assert hits[0]["matched_by"] == ["lexical"]


def test_find_skill_selects_exploit_ssrf_from_the_shipped_corpus(monkeypatch) -> None:
    """cases-v1 exploit query selects the exploit skill, not the analyst skill."""
    from pathlib import Path

    from decepticon.skillogy import embeddings
    from decepticon.tools.skills_registry import iter_skill_records

    skills_root = Path(__file__).resolve().parents[3] / "decepticon" / "skills"
    records = {record.id: record for record in iter_skill_records(skills_root)}
    analyst = records["/skills/standard/analyst/ssrf/SKILL.md"]
    exploit = records["/skills/standard/exploit/web/ssrf/SKILL.md"]
    incoming = [
        {
            "name": analyst.name,
            "path": analyst.id,
            "subdomain": "web",
            "description": analyst.description,
            "when_to_use": analyst.when_to_use,
        },
        {
            "name": exploit.name,
            "path": exploit.id,
            "subdomain": "web",
            "description": exploit.description,
            "when_to_use": exploit.when_to_use,
        },
    ]
    be = Neo4jBackend.__new__(Neo4jBackend)
    monkeypatch.setattr(
        Neo4jBackend, "_find_lexical", lambda *a, **k: [dict(row) for row in incoming]
    )
    monkeypatch.setattr(embeddings, "embed_text", lambda query: None)

    hits = be.find_skill(query="ssrf server side request forgery url fetch cloud metadata", limit=2)

    assert [hit["path"] for hit in hits][0] == exploit.id
    assert hits[0]["path"] != analyst.id


def test_rerank_keeps_semantic_best_ahead_of_generic_token_hit() -> None:
    """One generic shared word must not overtake the best incoming hit.

    Regression: the reranker used to sort by token score alone, discarding
    the incoming hybrid/RRF order — a correct skill sharing no words with
    the query (semantic/body-leg match) fell behind any scored hit.
    """
    from decepticon.skillogy.ranking import rerank_find_hits

    semantic_best = {
        "name": "mimikatz sekurlsa",
        "path": "/skills/standard/exploit/credentials/mimikatz/SKILL.md",
        "description": "pass the hash lateral movement",
        "when_to_use": "also known as sekurlsa",
    }
    generic = {
        "name": "viewer tool",
        "path": "/skills/standard/analyst/viewer/SKILL.md",
        "description": "memory viewer for analysts",
        "when_to_use": "viewer",
    }
    strong = {
        "name": "lsass dump",
        "path": "/skills/standard/exploit/credentials/lsass/SKILL.md",
        "description": "lsass memory dump credential extraction",
        "when_to_use": "lsass memory dump credential",
    }

    out = rerank_find_hits("lsass memory dump credential", [semantic_best, generic])
    assert [hit["path"] for hit in out] == [semantic_best["path"], generic["path"]]

    # A strong multi-field token match can still overtake the incoming
    # best — the token score refines the order, it does not freeze it.
    out = rerank_find_hits("lsass memory dump credential", [semantic_best, strong])
    assert [hit["path"] for hit in out] == [strong["path"], semantic_best["path"]]
    assert all("when_to_use" not in hit for hit in out)


def test_dedup_keeps_first_seen_record() -> None:
    # Same path in both legs: the lexical record (seen first) is kept, so the
    # output shape is the score-free one.
    lexical = [_rec("dup", "/dup", description="lexical desc")]
    semantic = [_rec("dup", "/dup", score=0.9, description="semantic desc")]
    out = Neo4jBackend._rrf_fuse(lexical, semantic, limit=10)
    assert len(out) == 1
    assert out[0]["description"] == "lexical desc"
    assert "score" not in out[0]
