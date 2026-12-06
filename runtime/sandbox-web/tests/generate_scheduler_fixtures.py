"""Generate curl-grid scheduler cases from the active Python _fetch_core source."""

import json
import os
import sys
import types

from decepticon_sandbox.web import fetch_chain

transport = types.ModuleType("decepticon_sandbox.web.transport")
transport.pool_enabled = lambda: False
transport.POOL = None
transport._host_of = lambda _: ""
transport._root_of = lambda _: ""
sys.modules[transport.__name__] = transport


PROFILES = {
    "unknown_challenge": {
        "tls_impersonate_candidates": [["safari", "chrome"]],
        "referer_strategies": ["self_root"],
        "url_transform_order": ["original", "drop_www"],
    }
}
MINIMAL_PROFILES = {
    "unknown_challenge": {
        "tls_impersonate_candidates": [["safari"]],
        "referer_strategies": ["self_root"],
        "url_transform_order": ["original"],
    }
}

CASES = [
    dict(name="probe_success", responses=["ok"]),
    dict(name="zero_budget_probe_first", responses=["blocked"], max_attempts=0),
    dict(name="zero_candidate_plan", responses=["blocked"], max_attempts=0, profile="minimal"),
    dict(name="entry_refusal", responses=[], scope="deny_all"),
    dict(name="transformed_scope_skip", responses=["blocked", "blocked"], scope="original_only"),
    dict(name="grid_success", responses=["blocked", "ok"]),
    dict(name="suspect_precedence", responses=["suspect", "blocked", "none", "blocked"]),
    dict(name="probe_rate_limit", responses=["rate"]),
    dict(name="probe_not_found", responses=["not_found"]),
    dict(name="probe_auth_required", responses=["auth"]),
    dict(name="grid_rate_limit", responses=["blocked", "rate"]),
    dict(name="no_responses", responses=["none", "none", "none", "none"]),
    dict(name="ssrf_redirect", responses=["ssrf", "none", "none", "none"]),
    dict(
        name="priority_and_hint",
        responses=["blocked", "ok"],
        impersonate_first="chrome",
        referer_strategy="none",
        priority={"transform": "drop_www", "impersonate": "safari", "referer": "self_root"},
    ),
    dict(name="mixed_case_root", url="HTTPS://WWW.Example.com:443/deep", responses=["ok"]),
]


class Response:
    def __init__(self, url, status, text):
        self.url = url
        self.status_code = status
        self.text = text
        self.content = text.encode()
        self.headers = {"content-type": "application/json"}
        self.cookies = {}


def response_for(name, url):
    if name == "ok":
        return Response(url, 200, '{"ok":true}'), None
    if name == "suspect":
        return Response(url, 200, "{}"), None
    if name == "rate":
        return Response(url, 429, "limited"), None
    if name == "not_found":
        return Response(url, 404, "missing"), None
    if name == "auth":
        return Response(url, 401, "auth"), None
    if name == "blocked":
        return Response(url, 500, "blocked"), None
    if name == "ssrf":
        return None, "ssrf_redirect_blocked: private address"
    return None, "no response"


def main():
    os.environ["INSANE_JITTER_MS_MIN"] = "0"
    os.environ["INSANE_JITTER_MS_MAX"] = "0"
    fetch_chain.last_load_error = lambda: None
    out = []
    for source in CASES:
        case = {"url": "https://www.example.com/deep", "scope": "all", **source}
        fetch_chain._load_profiles = lambda: (
            MINIMAL_PROFILES if case.get("profile") == "minimal" else PROFILES
        )
        sent = []
        pending = iter(case["responses"])

        def probe(url, *, impersonate, referer, timeout, scope_check=None):
            sent.append({"url": url, "impersonate": impersonate, "referer": referer})
            return response_for(next(pending), url)

        fetch_chain._curl_probe = probe
        allowed = None
        if case["scope"] == "deny_all":

            def allowed(_):
                return False
        elif case["scope"] == "original_only":

            def allowed(value):
                return value == case["url"]

        result = fetch_chain._fetch_core(
            case["url"],
            max_attempts=case.get("max_attempts"),
            user_hint={
                "impersonate_first": case.get("impersonate_first"),
                "referer_strategy": case.get("referer_strategy"),
            },
            priority=case.get("priority"),
            scope_check=allowed,
            enable_phase0=False,
            enable_playwright=False,
        )
        expected = result.to_dict()
        for row in expected["trace"]:
            row.pop("elapsed_s")
        expected["content"] = result.content
        out.append({**case, "requests": sent, "expected": expected})
    print(json.dumps(out, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
