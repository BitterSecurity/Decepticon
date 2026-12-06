from __future__ import annotations

import json
from dataclasses import asdict
from pathlib import Path
from types import SimpleNamespace

from decepticon_sandbox.web.fetch_chain import (
    Attempt,
    _build_result,
    _format_summary,
    _give_up,
    _untried_routes,
    _winning_route,
)


def attempt(verdict: str, **overrides: object) -> Attempt:
    fields = {
        "phase": "grid",
        "executor": "curl_cffi",
        "url": "https://example.test/page",
        "url_transform": "original",
        "impersonate": "chrome",
        "referer": "self_root",
        "status": 200,
        "body_size": 18,
        "verdict": verdict,
        "reasons": ["fixture_reason"],
        "elapsed_s": 0.125,
        "error": None,
    }
    fields.update(overrides)
    return Attempt(**fields)


def response(text: str, url: str | None = "https://example.test/final") -> SimpleNamespace:
    return SimpleNamespace(text=text, url=url)


def response_without_url(text: str) -> SimpleNamespace:
    return SimpleNamespace(text=text)


def observation(resp: SimpleNamespace | None, att: Attempt) -> dict:
    return {
        "response": vars(resp) if resp is not None else None,
        "attempt": asdict(att),
    }


cases = []


def add_case(
    name: str,
    *,
    mode: str,
    trace: list[Attempt],
    profile: str | None,
    planned: int,
    executed: int,
    exhausted: bool,
    stop: str,
    last: tuple[SimpleNamespace | None, Attempt] | None = None,
    suspect: tuple[SimpleNamespace | None, Attempt] | None = None,
    success: tuple[SimpleNamespace, Attempt] | None = None,
) -> None:
    if mode == "success":
        assert success is not None
        result = _build_result(
            success[0],
            success[1],
            trace,
            profile,
            planned=planned,
            executed=executed,
            grid_exhausted=exhausted,
            stop_reason=stop,
        )
    else:
        result = _give_up(
            trace,
            profile,
            last[0] if last else None,
            last[1] if last else None,
            suspect,
            planned=planned,
            executed=executed,
            grid_exhausted=exhausted,
            stop_reason=stop,
        )
    cases.append(
        {
            "name": name,
            "mode": mode,
            "progress": {
                "trace": [asdict(item) for item in trace],
                "profile_used": profile,
                "planned_attempts": planned,
                "executed_attempts": executed,
                "grid_exhausted": exhausted,
                "stop_reason": stop,
                "last": observation(*last) if last else None,
                "best_suspect": observation(*suspect) if suspect else None,
            },
            "success": observation(*success) if success else None,
            "expected": result.to_dict(),
            "expected_content": result.content,
            "expected_winning_route": _winning_route(result),
            "expected_summary": _format_summary(trace, profile, stop),
            "expected_untried": list(_untried_routes(stop, exhausted)),
        }
    )


probe = attempt("strong_ok", phase="probe", impersonate="safari", elapsed_s=0.0)
add_case(
    "probe_success",
    mode="success",
    trace=[probe],
    profile=None,
    planned=0,
    executed=1,
    exhausted=False,
    stop="success",
    success=(response("ASCII proof"), probe),
)

for name, resp in [
    ("success_null_url", response("null URL", None)),
    ("success_missing_url", response_without_url("missing URL")),
]:
    add_case(
        name,
        mode="success",
        trace=[probe],
        profile=None,
        planned=0,
        executed=1,
        exhausted=False,
        stop="success",
        success=(resp, probe),
    )

unicode_win = attempt("weak_ok", url_transform="drop_www", referer="none")
add_case(
    "unicode_grid_success",
    mode="success",
    trace=[attempt("challenge"), unicode_win],
    profile="akamai_bot_manager",
    planned=7,
    executed=2,
    exhausted=False,
    stop="success",
    success=(response("한글 😀 e\u0301"), unicode_win),
)

browser_win = attempt(
    "strong_ok",
    phase="fallback",
    executor="playwright_real_chrome",
    impersonate=None,
    referer="",
    url_transform="-",
)
add_case(
    "browser_success_has_no_route",
    mode="success",
    trace=[browser_win],
    profile=None,
    planned=2,
    executed=1,
    exhausted=False,
    stop="success",
    success=(response("browser"), browser_win),
)

older_win = attempt("strong_ok", phase="probe", impersonate="safari")
newer_win = attempt("weak_ok", phase="grid", impersonate="chrome")
add_case(
    "winning_route_uses_latest_eligible_curl",
    mode="success",
    trace=[older_win, newer_win, browser_win],
    profile="unknown_challenge",
    planned=2,
    executed=2,
    exhausted=False,
    stop="success",
    success=(response("browser after curl"), browser_win),
)

suspect = attempt("suspect_ok", phase="probe", impersonate="safari")
blocked = attempt("blocked", status=403, url="https://example.test/blocked")
add_case(
    "suspect_preferred_over_last",
    mode="failure",
    trace=[suspect, blocked],
    profile=None,
    planned=4,
    executed=2,
    exhausted=False,
    stop="budget",
    last=(response("last blocked", "https://example.test/blocked"), blocked),
    suspect=(response("suspect 😀", "https://example.test/suspect"), suspect),
)

for name, resp in [
    ("failure_null_url", response("null URL", None)),
    ("failure_missing_url", response_without_url("missing URL")),
]:
    add_case(
        name,
        mode="failure",
        trace=[blocked],
        profile=None,
        planned=1,
        executed=1,
        exhausted=True,
        stop="exhausted",
        last=(resp, blocked),
    )

add_case(
    "browser_suspect_without_response",
    mode="failure",
    trace=[blocked, suspect],
    profile="unknown_challenge",
    planned=3,
    executed=1,
    exhausted=True,
    stop="exhausted",
    last=(response("blocked"), blocked),
    suspect=(None, suspect),
)

for status, verdict in [(429, "rate_limited"), (404, "not_found"), (401, "auth_required")]:
    terminal = attempt(verdict, status=status)
    add_case(
        f"terminal_{status}",
        mode="failure",
        trace=[terminal],
        profile="unknown_challenge",
        planned=0,
        executed=1,
        exhausted=False,
        stop=verdict,
        last=(response(f"HTTP {status}"), terminal),
    )

challenge = attempt("challenge", status=403)
add_case(
    "grid_exhausted",
    mode="failure",
    trace=[challenge],
    profile="unknown_challenge",
    planned=1,
    executed=2,
    exhausted=True,
    stop="exhausted",
    last=(response("challenge"), challenge),
)

add_case(
    "no_response",
    mode="failure",
    trace=[attempt("unknown", error="no response")],
    profile=None,
    planned=0,
    executed=1,
    exhausted=False,
    stop="error",
)

r7_trace = [attempt("challenge", elapsed_s=0.0) for _ in range(6)]
r7_trace[5] = attempt("blocked", status=403)
add_case(
    "r7_hint_and_first_five",
    mode="failure",
    trace=r7_trace,
    profile="cloudflare_turnstile",
    planned=6,
    executed=6,
    exhausted=True,
    stop="exhausted",
    last=(response("blocked"), r7_trace[-1]),
)

output = Path("runtime/sandbox-web/tests/fixtures/reporting.json")
output.parent.mkdir(parents=True, exist_ok=True)
sparse_attempt_input = {
    "phase": "grid",
    "executor": "curl_cffi",
    "url": "https://example.test/sparse",
    "url_transform": "original",
    "impersonate": None,
    "referer": "",
}
sparse_attempt_expected = asdict(Attempt(**sparse_attempt_input))
output.write_text(
    json.dumps(
        {
            "source": "fetch_chain.py",
            "sparse_attempt_input": sparse_attempt_input,
            "sparse_attempt_expected": sparse_attempt_expected,
            "cases": cases,
        },
        ensure_ascii=False,
        indent=2,
    )
    + "\n",
    encoding="utf-8",
)
print(f"wrote {len(cases)} reporting cases to {output}")
