import json
import os
import sys
import types

from decepticon_sandbox.web import fetch_chain, phase0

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

CASES = [
    dict(
        name="phase0_success",
        url="https://www.reddit.com/r/rust",
        phase0=[{"status": 200, "text": "<rss>한글</rss>"}],
        curl=[],
    ),
    dict(
        name="warning_then_success",
        url="https://www.reddit.com/r/rust",
        phase0=[{"status": 200, "text": "<rss>ok</rss>"}],
        curl=[],
        warning="fixture loader warning",
    ),
    dict(
        name="phase0_failure_probe_success",
        url="https://www.reddit.com/r/rust",
        phase0=[{"status": 403, "text": "denied"}, {"status": 403, "text": "denied"}],
        curl=["ok"],
    ),
    dict(
        name="phase0_failure_grid_success",
        url="https://www.reddit.com/r/rust",
        phase0=[{"status": 403, "text": "denied"}, {"status": 403, "text": "denied"}],
        curl=["blocked", "ok"],
    ),
    dict(
        name="warning_then_grid_failure",
        url="https://www.reddit.com/r/rust",
        phase0=[{"status": 403, "text": "denied"}, {"status": 403, "text": "denied"}],
        curl=["blocked", "blocked"],
        warning="fixture loader warning",
        max_attempts=2,
    ),
    dict(
        name="phase0_exception", url="https://[x]/", phase0=[], curl=["ok"], referer_strategy="none"
    ),
    dict(
        name="entry_roe_refusal",
        url="https://www.reddit.com/r/rust",
        phase0=[],
        curl=[],
        scope="deny",
    ),
    dict(
        name="warning_entry_refusal",
        url="https://www.reddit.com/r/rust",
        phase0=[],
        curl=[],
        scope="deny",
        warning="fixture loader warning",
    ),
    dict(name="unrecognized_host", url="https://example.test/page", phase0=[], curl=["ok"]),
]


class Response:
    def __init__(self, url, status, text):
        self.url = url
        self.status_code = status
        self.text = text
        self.content = text.encode()
        self.headers = {"content-type": "application/json"}
        self.cookies = {}


def main():
    os.environ["INSANE_JITTER_MS_MIN"] = "0"
    os.environ["INSANE_JITTER_MS_MAX"] = "0"
    fetch_chain._load_profiles = lambda: PROFILES
    output = []
    for source in CASES:
        case = {"scope": "all", "warning": None, "max_attempts": None, **source}
        fetch_chain.last_load_error = lambda: case["warning"]
        phase0_events = iter(case["phase0"])
        curl_events = iter(case["curl"])
        phase0_calls = []
        curl_calls = []

        def get(url, *, impersonate="safari", timeout=15, scope_check=None):
            phase0_calls.append({"url": url, "impersonate": impersonate, "timeout": timeout})
            event = next(phase0_events)
            return Response(url, event["status"], event["text"])

        def probe(url, *, impersonate, referer, timeout, scope_check=None):
            curl_calls.append({"url": url, "impersonate": impersonate, "referer": referer})
            kind = next(curl_events)
            if kind == "ok":
                return Response(url, 200, '{"ok":true}'), None
            if kind == "blocked":
                return Response(url, 500, "blocked"), None
            raise AssertionError(kind)

        phase0._cffi_get = get
        fetch_chain._curl_probe = probe
        scope_check = (lambda _: False) if case["scope"] == "deny" else (lambda _: True)
        result = fetch_chain._fetch_core(
            case["url"],
            scope_check=scope_check,
            max_attempts=case["max_attempts"],
            user_hint={"referer_strategy": case.get("referer_strategy")},
            enable_phase0=True,
            enable_playwright=False,
        )
        expected = result.to_dict()
        for row in expected["trace"]:
            row.pop("elapsed_s")
        expected["content"] = result.content
        assert list(phase0_events) == [], case["name"]
        assert list(curl_events) == [], (case["name"], curl_calls, expected)
        output.append(
            {**case, "phase0_calls": phase0_calls, "curl_calls": curl_calls, "expected": expected}
        )
    print(json.dumps(output, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
