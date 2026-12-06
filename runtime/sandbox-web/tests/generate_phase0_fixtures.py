"""Record route decisions from the active Python Phase-0 implementation."""

import json
import types

from decepticon_sandbox.web import phase0, safety

CASES = [
    {"name": "spoofed_host", "url": "https://reddit.com.evil.test/r/rust", "events": []},
    {"name": "malformed_bracket_host", "url": "https://[x]/", "events": []},
    {
        "name": "reddit_rss",
        "url": "https://www.reddit.com/r/rust/?sort=new",
        "events": [
            {"status": 200, "text": "<rss>한글</rss>"},
        ],
    },
    {
        "name": "reddit_invalid_port_detection",
        "url": "https://reddit.com:bad/r/rust",
        "events": [
            {"status": 200, "text": "<rss>post</rss>"},
        ],
    },
    {
        "name": "reddit_json_fallback",
        "url": "https://reddit.com/r/rust",
        "events": [
            {"status": 403, "text": "blocked"},
            {"status": 200, "text": ' {"posts": []}'},
        ],
    },
    {
        "name": "reddit_comment_fragment",
        "url": "https://reddit.com/r/rust/comments/123/post#frag",
        "events": [
            {"status": 200, "text": "<feed>post</feed>"},
        ],
    },
    {
        "name": "reddit_failure_and_exception",
        "url": "https://reddit.com/r/rust",
        "events": [
            {"error": "ConnectionError"},
            {"status": 403, "text": "denied"},
        ],
    },
    {
        "name": "x_tweet_result",
        "url": "https://x.com/user/status/12345",
        "events": [
            {"status": 200, "text": '{"text":"hi"}'},
        ],
    },
    {
        "name": "x_nan_text",
        "url": "https://x.com/user/status/12345",
        "events": [
            {"status": 200, "text": '{"text":NaN}'},
        ],
    },
    {
        "name": "x_infinity_text",
        "url": "https://x.com/user/status/12345",
        "events": [
            {"status": 200, "text": '{"text":Infinity}'},
        ],
    },
    {
        "name": "x_negative_infinity_text",
        "url": "https://x.com/user/status/12345",
        "events": [
            {"status": 200, "text": '{"text":-Infinity}'},
        ],
    },
    {
        "name": "x_oembed_fallback",
        "url": "https://twitter.com/user/statuses/12345",
        "events": [
            {"status": 200, "text": '{"text":""}'},
            {"status": 200, "text": '{"html":"<p>tweet</p>"}'},
        ],
    },
    {
        "name": "x_timeline_retry",
        "url": "https://x.com/SomeUser",
        "events": [
            {"status": 429, "text": "limited"},
            {"status": 200, "text": "__NEXT_DATA__"},
        ],
    },
    {"name": "x_reserved_handle", "url": "https://x.com/SEARCH", "events": []},
    {
        "name": "youtube_success",
        "url": "https://youtu.be/abc",
        "events": [
            {"kind": "yt_dlp", "returncode": 0, "stdout": ' {"title":"video"} ', "stderr": ""},
        ],
    },
    {
        "name": "youtube_missing_binary",
        "url": "https://youtube.com/watch?v=abc",
        "events": [
            {"kind": "yt_dlp", "error": "FileNotFoundError"},
        ],
    },
    {
        "name": "youtube_scope_refusal",
        "url": "https://youtube.com/watch?v=abc",
        "events": [],
        "scope": "deny",
    },
    {
        "name": "github_repo",
        "url": "https://www.github.com/owner/repo.git/issues",
        "events": [
            {"status": 200, "text": '{"full_name":"owner/repo"}'},
        ],
    },
    {
        "name": "github_unrelated_nan",
        "url": "https://github.com/owner/repo",
        "events": [
            {"status": 200, "text": '{"full_name":"owner/repo","stars":NaN}'},
        ],
    },
    {"name": "github_reserved", "url": "https://github.com/features/actions", "events": []},
    {
        "name": "npm_scoped",
        "url": "https://npmjs.com/package/@scope/name/v/2.0",
        "events": [
            {"status": 200, "text": '{"name":"@scope/name"}'},
        ],
    },
    {"name": "npm_no_package", "url": "https://npmjs.com/search?q=test", "events": []},
    {
        "name": "pypi_project",
        "url": "https://pypi.org/project/requests/2.0/",
        "events": [
            {"status": 200, "text": '{"info":{"name":"requests"}}'},
        ],
    },
    {
        "name": "pypi_bad_json",
        "url": "https://pypi.org/project/requests/",
        "events": [
            {"status": 200, "text": "not json"},
        ],
    },
    {
        "name": "x_non_object_json",
        "url": "https://x.com/a/status/123",
        "events": [
            {"status": 200, "text": "[]"},
            {"status": 404, "text": "missing"},
        ],
    },
]


class Response:
    def __init__(self, status, body):
        self.status_code = status
        self.text = body

    def json(self):
        return json.loads(self.text)


def route_cases():
    original_get = phase0._cffi_get
    original_run = phase0.subprocess.run
    original_classify = safety.classify_url
    safety.classify_url = lambda *_, **__: (True, "mock_allowed")
    output = []
    try:
        for source in CASES:
            case = {"scope": "all", **source}
            pending = iter(case["events"])
            calls = []

            def get(url, *, impersonate="safari", timeout=15, scope_check=None):
                calls.append(
                    {"kind": "http", "url": url, "impersonate": impersonate, "timeout": timeout}
                )
                event = next(pending)
                if "error" in event:
                    raise type(event["error"], (Exception,), {})()
                return Response(event["status"], event["text"])

            def run(args, *, capture_output, text, timeout):
                calls.append({"kind": "yt_dlp", "url": args[-1], "timeout": timeout})
                assert args[:3] == ["yt-dlp", "--dump-json", "--skip-download"]
                assert capture_output is True and text is True
                event = next(pending)
                assert event["kind"] == "yt_dlp"
                if "error" in event:
                    if event["error"] == "FileNotFoundError":
                        raise FileNotFoundError()
                    raise type(event["error"], (Exception,), {})()
                return types.SimpleNamespace(
                    returncode=event["returncode"], stdout=event["stdout"], stderr=event["stderr"]
                )

            phase0._cffi_get = get
            phase0.subprocess.run = run
            scope_check = (lambda _: False) if case["scope"] == "deny" else None
            try:
                result = phase0.route(case["url"], timeout=12, scope_check=scope_check)
                error = None
            except Exception as raised:
                result = None
                error = {"type": type(raised).__name__, "message": str(raised)}
            assert list(pending) == [], case["name"]
            output.append({**case, "calls": calls, "expected": result, "error": error})
    finally:
        phase0._cffi_get = original_get
        phase0.subprocess.run = original_run
        safety.classify_url = original_classify
    return output


def gate_cases():
    original_classify = safety.classify_url
    output = []
    try:
        for name, scope_allowed, classifier in [
            ("roe_precedes_ssrf", False, (False, "ip_blocked:127.0.0.1")),
            ("ssrf_refusal", True, (False, "ip_blocked:127.0.0.1")),
        ]:
            calls = []

            def classify(url, *, allow_private):
                calls.append(url)
                return classifier

            safety.classify_url = classify
            try:
                phase0._cffi_get(
                    "http://127.0.0.1/private",
                    timeout=12,
                    scope_check=lambda _: scope_allowed,
                )
            except Exception as error:
                output.append(
                    {
                        "name": name,
                        "scope_allowed": scope_allowed,
                        "classifier_calls": calls,
                        "error_type": type(error).__name__,
                        "error": str(error),
                    }
                )
            else:
                raise AssertionError(f"{name} unexpectedly fetched")
    finally:
        safety.classify_url = original_classify
    return output


if __name__ == "__main__":
    print(
        json.dumps({"routes": route_cases(), "gates": gate_cases()}, indent=2, ensure_ascii=False)
    )
