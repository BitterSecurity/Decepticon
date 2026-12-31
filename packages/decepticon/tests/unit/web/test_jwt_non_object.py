"""``parse_token`` reports odd but valid JSON as findings instead of raising."""

from __future__ import annotations

import base64

import pytest

from decepticon.tools.web.jwt import parse_token


def _token(header: str, body: str) -> str:
    parts = (base64.urlsafe_b64encode(p.encode()).rstrip(b"=").decode() for p in (header, body))
    return ".".join((*parts, "c2ln"))


@pytest.mark.parametrize("value", ["[1]", "null", '"x"', "5"])
def test_non_object_header_and_body_become_findings(value: str) -> None:
    findings = parse_token(_token(value, value)).findings

    assert "header is not a JSON object" in findings
    assert "body is not a JSON object" in findings


def test_non_numeric_exp_is_reported_not_compared() -> None:
    parsed = parse_token(_token('{"alg":"HS256"}', '{"exp":"1700000000"}'))

    assert parsed.claims.expired is False
    assert parsed.claims.exp == "1700000000"
    assert any(f.startswith("exp is not a number") for f in parsed.findings)
