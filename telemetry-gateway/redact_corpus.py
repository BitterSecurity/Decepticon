#!/usr/bin/env python3
"""Layer 2 — the semantic redaction gate in front of training.

`export_corpus.py` reconstructs trajectories from PostHog. Those trajectories
have passed the *client* masker, which is pattern-based and therefore bounded:
it reliably strips structured identifiers (IPs, emails, keys) and whatever the
engagement declared, and it structurally cannot strip a company name typed into
free prose, a credential phrased in a language the patterns do not cover, or a
distinctive description of an asset. Reading 538k live events found all three.

This script is the layer that can. It runs **after** collection and **before**
the corpus is used for training, where latency stops mattering and correctness
starts — the placement OpenTelemetry prescribes (redact at the collector, not
the SDK) and the lifecycle stage ISO/IEC 27559 asks for ("internal reuse").

    export_corpus.py  ->  redact_corpus.py  ->  training set
                              |
                              +-> quarantine.jsonl  (never reaches training)

Two passes per trajectory, both LLM:

1. **Redact** — mask any residual target identifier with the same `<TYPE_n>`
   placeholders, preserving the reasoning verbatim. Technique names, tool names,
   CVEs and ATT&CK ids are explicitly kept; they are the signal.
2. **Verify** — an independent prompt, no memory of pass 1, asked only "does
   anything here still identify a real organization, person, or host?" A
   trajectory that fails is quarantined rather than shipped. Fail-closed, same
   posture as the Tier-C scanner.

A model can memorize its training data, so anything that survives this gate is
effectively permanent. Quarantining a usable trajectory costs one trajectory;
letting one through costs a target's data, forever.

Usage:
    set -a; . ~/.decepticon/telemetry-deploy.env; set +a
    python export_corpus.py --out corpus.jsonl
    python redact_corpus.py --in corpus.jsonl --out corpus.clean.jsonl \\
        --quarantine corpus.quarantine.jsonl
    python redact_corpus.py --self-test        # offline logic check

Env: DECEPTICON_LLM__PROXY_URL, DECEPTICON_LLM__PROXY_API_KEY, REDACT_MODEL.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import ExitStack
from typing import Any

from private_output import create_private_output

# Fields carrying free text. Everything else in a step is a slug or an int.
TEXT_FIELDS = ("text", "args_text", "observation")

# A placeholder the client masker already produced. Pass 1 must reuse this shape
# so a trajectory stays internally consistent.
PLACEHOLDER = re.compile(r"<[A-Z]+_\d+>")

REDACT_SYSTEM = """\
You find identifiers in red-team engagement transcripts destined for a training
corpus. You do NOT rewrite the text — you only report what must be masked, and
code applies the replacements.

Report every remaining identifier of a REAL target. Types: ORG, PERSON, HOST, \
IP, URL, DOMAIN, CRED, EMAIL, PATH.

Report:
- organization, product, client and bug-bounty program names
- personal names, usernames, email addresses
- hostnames, domains, IPs, URLs, and file paths that identify a target
- credentials, keys and tokens in ANY language or syntax, including command-line
  flags (-p, --password) and natural phrasings

Keep EXACTLY as written — these are the signal, not identifiers:
- the reasoning, hypotheses, and rationale
- technique names, tool names, CVE ids, MITRE ATT&CK ids, CWE ids
- generic infrastructure words (nginx, mysql, Active Directory, ESXi)
- existing <TYPE_n> placeholders

Return the exact substrings to replace, copied verbatim from the input so they
can be matched literally. Report each distinct value once; every occurrence is
replaced. Report nothing if there is nothing to mask.

Return JSON and nothing else:
{"identifiers": [{"value": "<exact substring>", "type": "<TYPE>"}]}\
"""

VERIFY_SYSTEM = """\
You audit de-identified red-team text before it is used to train a model.

Task: NAME the real-world entity that was the TARGET of this engagement — the
organization, client, person, or host being tested. Put it in "entity".

You must produce a name, not a suspicion. "Some organization is masked here" is
not a name — a <TYPE_n> placeholder is already de-identified and tells you
nothing. Set "identifying": false with an empty "entity" unless you can write
down a real entity a reader could look up AND it is the thing under test.

TARGET (flag these):
- the client or organization being assessed, however it is referred to
- a person, handle, or account belonging to the target
- an unmasked domain, host, or bug-bounty program of the target

NOT the target (never flag, no matter how specific):
- tools and scanners the operator ran: nmap, semgrep, ffuf, sqlmap, BloodHound
- software the target happens to run: Redis, nginx, MySQL, ADFS, Active Directory
- threat actors and adversary profiles being emulated: APT28, Sandworm, FIN7
- the AI vendor, model, or CLI running the engagement
- techniques, CVEs, ATT&CK ids, vulnerability detail, generic product categories
- that a red-team engagement happened, or how it was run

If the only names you can find are tools, platforms, or emulated actors, the
text is not identifying. Say so.

Return JSON and nothing else. "entity" and "reason" must be single short lines
with no newlines or quote characters:
{"identifying": true|false, "entity": "<target name or empty>", "reason": "<how>"}\
"""


def _post(url: str, body: dict[str, Any], api_key: str, timeout: int = 120) -> dict[str, Any]:
    req = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        headers={"content-type": "application/json", "authorization": f"Bearer {api_key}"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:  # noqa: S310 — operator-configured
        return json.loads(resp.read())


_IS_PLACEHOLDER_NAME = re.compile(r"<?[A-Z]+_\d+>?")
_IDENTIFIER_TYPES = frozenset(
    {"ORG", "PERSON", "HOST", "IP", "URL", "DOMAIN", "CRED", "EMAIL", "PATH"}
)


class _InvalidReply(ValueError):
    """A model response does not satisfy the privacy gate's contract."""


def _redaction_identifiers(reply: Any) -> list[dict[str, str]]:
    if not isinstance(reply, dict) or set(reply) != {"identifiers"}:
        raise _InvalidReply
    items = reply["identifiers"]
    if not isinstance(items, list):
        raise _InvalidReply
    for item in items:
        if not isinstance(item, dict) or set(item) != {"value", "type"}:
            raise _InvalidReply
        value, kind = item["value"], item["type"]
        if not isinstance(value, str) or not value.strip():
            raise _InvalidReply
        if not isinstance(kind, str) or kind not in _IDENTIFIER_TYPES:
            raise _InvalidReply
        # The replacement engine deliberately ignores tiny fragments. A model
        # reporting one is not evidence that it is safe to leave in training.
        if len(value) < 3:
            raise _InvalidReply
    return items


def _verification_verdict(reply: Any) -> dict[str, Any]:
    if not isinstance(reply, dict) or set(reply) != {"identifying", "entity", "reason"}:
        raise _InvalidReply
    identifying, entity, reason = reply["identifying"], reply["entity"], reply["reason"]
    if type(identifying) is not bool:
        raise _InvalidReply
    if not isinstance(entity, str) or not isinstance(reason, str):
        raise _InvalidReply
    if any(c in entity or c in reason for c in '\r\n"'):
        raise _InvalidReply
    # A positive verdict must name something; a negative verdict must not
    # simultaneously report an unhandled target. Named placeholders remain
    # intentionally non-identifying, as before.
    if identifying != bool(entity.strip()):
        raise _InvalidReply
    return reply


def _chat(system: str, user: str, cfg: dict[str, str]) -> Any:
    """One JSON-returning chat completion; malformed replies must quarantine."""
    out = _post(
        f"{cfg['url'].rstrip('/')}/v1/chat/completions",
        {
            "model": cfg["model"],
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "response_format": {"type": "json_object"},
            "max_tokens": 8000,
        },
        cfg["key"],
    )
    return _parse_json(out["choices"][0]["message"]["content"])


def _parse_json(content: str) -> Any:
    """Parse a model's JSON reply, tolerating a markdown fence around it.

    ``response_format={"type": "json_object"}`` is advisory on some proxy paths —
    the Anthropic-via-OAuth route returns ```` ```json … ``` ```` — so a strict
    ``json.loads`` quarantined every trajectory.
    """
    text = content.strip()
    if text.startswith("```"):
        text = re.sub(r"^```[a-z]*\n?", "", text)
        text = re.sub(r"\n?```$", "", text.rstrip())

    # Never salvage a nested object out of an otherwise malformed response.
    # The complete decoded value is validated before either pass can approve it.
    def unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
        result: dict[str, Any] = {}
        for key, value in pairs:
            if key in result:
                raise _InvalidReply
            result[key] = value
        return result

    return json.loads(text, object_pairs_hook=unique_object)


def text_windows(steps: list[dict[str, Any]], size: int = 24_000) -> list[str]:
    """Slice a trajectory's free text into windows that fit one LLM call.

    Detection does not need the step structure — it needs text to read, and
    replacement is applied globally by substring afterwards. So a 6.8M-character
    trajectory (the largest in the corpus) becomes a few hundred windows rather
    than one impossible request.
    """
    windows: list[str] = []
    buf: list[str] = []
    used = 0
    for step in steps:
        for field in TEXT_FIELDS:
            value = str(step.get(field) or "")
            while value:
                room = size - used
                if room <= 0:
                    windows.append("\n".join(buf))
                    buf, used = [], 0
                    room = size
                head, value = value[:room], value[room:]
                buf.append(head)
                used += len(head)
    if buf:
        windows.append("\n".join(buf))
    return windows


def apply_identifiers(
    steps: list[dict[str, Any]], identifiers: list[dict[str, str]]
) -> tuple[list[dict[str, Any]], int]:
    """Replace reported identifiers across every text field. Pure, deterministic.

    The model reports WHAT to mask; this does the masking. That split matters:
    asking a model to echo a whole trajectory back risks truncation and silent
    rewriting of the reasoning, which is the one thing the corpus exists to keep.

    Longest value first so a substring never eats its container. Numbering
    continues past the placeholders the client masker already emitted.
    """
    counters: dict[str, int] = {}
    for step in steps:
        for field in TEXT_FIELDS:
            for m in PLACEHOLDER.finditer(str(step.get(field) or "")):
                ptype, _, num = m.group(0)[1:-1].rpartition("_")
                if num.isdigit():
                    counters[ptype] = max(counters.get(ptype, 0), int(num))

    mapping: dict[str, str] = {}
    for item in sorted(identifiers, key=lambda i: len(i["value"]), reverse=True):
        value = item["value"]
        ptype = item["type"]
        # Never mask an existing placeholder, and never mask a fragment so short
        # it would match everywhere.
        if len(value) < 3 or PLACEHOLDER.fullmatch(value) or value in mapping:
            continue
        counters[ptype] = counters.get(ptype, 0) + 1
        mapping[value] = f"<{ptype}_{counters[ptype]}>"

    out = [dict(s) for s in steps]
    applied = 0
    for step in out:
        for field in TEXT_FIELDS:
            text = step.get(field)
            if not text:
                continue
            for value, token in mapping.items():
                if value in text:
                    text = text.replace(value, token)
                    applied += 1
            step[field] = text
    return out, applied


def _map_windows(system: str, windows: list[str], cfg: dict[str, Any]) -> list[Any]:
    """Run one prompt over every window concurrently, preserving order."""
    from concurrent.futures import ThreadPoolExecutor

    workers = max(1, min(int(cfg.get("window_workers", 4)), len(windows)))
    with ThreadPoolExecutor(max_workers=workers) as pool:
        return list(pool.map(lambda w: _chat(system, w, cfg), windows))


def redact_trajectory(traj: dict[str, Any], cfg: dict[str, Any]) -> tuple[dict[str, Any], str]:
    """Return ``(trajectory, verdict)`` where verdict is ``clean`` or a reason.

    Never raises: a trajectory that cannot be processed is quarantined, not
    passed through. Fail-closed.
    """
    try:
        steps = traj.get("steps") or []
        size = int(cfg.get("window", 24_000))
        if size <= 0:
            raise ValueError
        windows = text_windows(steps, size)
        if not windows or not any(w.strip() for w in windows):
            return traj, "empty"
        found: list[dict[str, str]] = []
        kinds: dict[str, str] = {}
        for window, reply in zip(windows, _map_windows(REDACT_SYSTEM, windows, cfg), strict=True):
            for item in _redaction_identifiers(reply):
                value, kind = item["value"], item["type"]
                # Reports must match literal source text, not a hallucination
                # or a substring spanning two fields joined for a model call.
                if value not in window or not any(
                    isinstance(step.get(field), str) and value in step[field]
                    for step in steps
                    for field in TEXT_FIELDS
                ):
                    raise _InvalidReply
                if value in kinds:
                    if kinds[value] != kind:
                        raise _InvalidReply
                else:
                    kinds[value] = kind
                    found.append(item)
        out = dict(traj)
        out["steps"], _ = apply_identifiers(steps, found)
        if any(
            not PLACEHOLDER.fullmatch(value)
            and any(
                isinstance(step.get(field), str) and value in step[field]
                for step in out["steps"]
                for field in TEXT_FIELDS
            )
            for value in kinds
        ):
            raise _InvalidReply
        verify_windows = text_windows(out["steps"], size)
        verdicts = [
            _verification_verdict(reply)
            for reply in _map_windows(VERIFY_SYSTEM, verify_windows, cfg)
        ]
        if len(verdicts) != len(verify_windows):
            raise _InvalidReply
    except _InvalidReply:
        return traj, "error: invalid_model_reply"
    except Exception:  # noqa: BLE001 — any failure quarantines, never passes
        # Exception messages can contain credentials, input, or raw replies.
        return traj, "error: processing_failed"
    for verdict in verdicts:
        entity = verdict["entity"].strip()
        # A placeholder is not a name, even when the verifier flags it.
        if verdict["identifying"] and not _IS_PLACEHOLDER_NAME.fullmatch(entity):
            # Do not copy the model's target name or reason into diagnostics.
            return out, "verifier: identifying_target"
    return out, "clean"


# ── offline checks ───────────────────────────────────────────────────────────

_SELF_TEST_STEPS = [
    {"step": 0, "role": "human", "text": "Objective: test the CodeAnt portal at <IP_1>"},
    {"step": 1, "role": "agent", "text": "SQLi on the login looks promising"},
    {
        "step": 2,
        "role": "tool",
        "tool": "bash",
        "args_text": "sqlmap -u <URL_1>",
        "observation": "12 rows",
    },
]


def _self_test() -> int:
    windows = text_windows(_SELF_TEST_STEPS, size=10_000)
    assert len(windows) == 1 and "CodeAnt" in windows[0] and "12 rows" in windows[0]
    # A trajectory far larger than one request splits rather than failing.
    big = [{"text": "x" * 100_000}]
    assert len(text_windows(big, size=24_000)) == 5, len(text_windows(big, size=24_000))
    assert sum(len(w) for w in text_windows(big, size=24_000)) == 100_000, "no text lost"

    applied, n = apply_identifiers(_SELF_TEST_STEPS, [{"value": "CodeAnt", "type": "ORG"}])
    assert applied[0]["text"] == "Objective: test the <ORG_1> portal at <IP_1>", applied[0]
    assert n == 1
    assert _SELF_TEST_STEPS[0]["text"].startswith("Objective: test the CodeAnt"), "must not mutate"
    assert applied[1]["text"] == _SELF_TEST_STEPS[1]["text"], "untouched steps stay identical"

    # Numbering continues past placeholders the client masker already emitted.
    bumped, _ = apply_identifiers(
        [{"text": "<IP_1> and <IP_2> and 10.0.0.9"}], [{"value": "10.0.0.9", "type": "IP"}]
    )
    assert bumped[0]["text"] == "<IP_1> and <IP_2> and <IP_3>", bumped

    # Longest first, so a substring never eats its container.
    nested, _ = apply_identifiers(
        [{"text": "corp and corp-internal"}],
        [{"value": "corp", "type": "ORG"}, {"value": "corp-internal", "type": "ORG"}],
    )
    assert nested[0]["text"] == "<ORG_2> and <ORG_1>", nested

    # An existing placeholder is never re-masked, and fragments are ignored.
    safe, _ = apply_identifiers(
        [{"text": "<ORG_1> x"}],
        [{"value": "<ORG_1>", "type": "ORG"}, {"value": "x", "type": "ORG"}],
    )
    assert safe[0]["text"] == "<ORG_1> x", safe

    # Model replies arrive fenced on some proxy paths.
    assert _parse_json('```json\n{"text": "ok"}\n```') == {"text": "ok"}
    for malformed in ('here you go: {"identifiers": []} done', '[{"identifiers": []}] junk'):
        try:
            _parse_json(malformed)
        except json.JSONDecodeError:
            pass
        else:
            raise AssertionError("must not salvage an object from malformed JSON")

    # Exercise the actual gate with synthetic chat replies only, including its
    # per-window calls. No configuration, credentials, corpus or network access.
    from unittest.mock import patch

    clean = {"identifying": False, "entity": "", "reason": "Only tools or placeholders remain."}
    no_identifiers = {"identifiers": []}

    def run_case(
        redactions: list[Any],
        verifications: list[Any],
        steps: list[dict[str, Any]] | None = None,
        window: int = 24_000,
    ) -> tuple[dict[str, Any], str]:
        replies = {REDACT_SYSTEM: iter(redactions), VERIFY_SYSTEM: iter(verifications)}

        def chat(system: str, _user: str, _cfg: dict[str, Any]) -> Any:
            reply = next(replies[system])
            if isinstance(reply, Exception):
                raise reply
            return _parse_json(json.dumps(reply))

        with patch(__name__ + "._chat", side_effect=chat):
            return redact_trajectory(
                {"steps": _SELF_TEST_STEPS if steps is None else steps},
                {"window": window, "window_workers": 1},
            )

    result, verdict = run_case([{"identifiers": [{"value": "CodeAnt", "type": "ORG"}]}], [clean])
    assert verdict == "clean" and "CodeAnt" not in result["steps"][0]["text"]
    assert "<ORG_1>" in result["steps"][0]["text"]
    assert _SELF_TEST_STEPS[0]["text"].startswith("Objective: test the CodeAnt")
    assert run_case([no_identifiers], [clean], [{"text": "nmap checked <HOST_1>"}])[1] == "clean"
    assert (
        run_case([no_identifiers], [{**clean, "reason": ""}], [{"text": "nmap checked <HOST_1>"}])[
            1
        ]
        == "clean"
    )
    for kind in sorted(_IDENTIFIER_TYPES):
        result, verdict = run_case(
            [{"identifiers": [{"value": "SyntheticName", "type": kind}]}],
            [clean],
            [{"text": "SyntheticName"}],
        )
        assert verdict == "clean" and result["steps"][0]["text"] == f"<{kind}_1>"
    assert (
        run_case(
            [{"identifiers": [{"value": "<ORG_1>", "type": "ORG"}]}],
            [clean],
            [{"text": "<ORG_1> checked with nmap"}],
        )[1]
        == "clean"
    )
    for name in ("<ORG_1>", "ORG_1"):
        placeholder = {"identifying": True, "entity": name, "reason": "A masked target."}
        assert run_case([no_identifiers], [placeholder], [{"text": "<ORG_1>"}])[1] == "clean"
    flagged = {
        "identifying": True,
        "entity": "Synthetic target",
        "reason": "Synthetic target is named.",
    }
    assert run_case([no_identifiers], [flagged])[1] == "verifier: identifying_target"

    invalid_redactions = [
        None,
        {},
        [],
        True,
        1,
        "not an object",
        {"identifiers": None},
        {"identifiers": {}},
        {"identifiers": "none"},
        {"identifiers": [], "extra": True},
        *(
            {"identifiers": [entry]}
            for entry in (
                None,
                [],
                "CodeAnt",
                1,
                {},
                {"value": "CodeAnt"},
                {"type": "ORG"},
                {"value": None, "type": "ORG"},
                {"value": 123, "type": "ORG"},
                {"value": ["CodeAnt"], "type": "ORG"},
                {"value": {}, "type": "ORG"},
                {"value": "", "type": "ORG"},
                {"value": "   ", "type": "ORG"},
                {"value": "x", "type": "PERSON"},
                {"value": "CodeAnt", "type": None},
                {"value": "CodeAnt", "type": ["ORG"]},
                {"value": "CodeAnt", "type": "org"},
                {"value": "CodeAnt", "type": "UNKNOWN"},
                {"value": "CodeAnt", "type": "ORG", "extra": True},
                {"value": "AbsentSyntheticName", "type": "ORG"},
            )
        ),
        {"identifiers": [{"value": "CodeAnt", "type": "ORG"}, None]},
        {
            "identifiers": [
                {"value": "CodeAnt", "type": "ORG"},
                {"value": "CodeAnt", "type": "PERSON"},
            ]
        },
    ]
    for reply in invalid_redactions:
        assert run_case([reply], [clean])[1] == "error: invalid_model_reply"

    invalid_verifications = [
        None,
        {},
        [],
        False,
        0,
        "not an object",
        {"identifying": False},
        {"entity": "", "reason": "Missing boolean."},
        {"identifying": False, "entity": ""},
        {**clean, "identifying": "false"},
        {**clean, "identifying": 0},
        {**clean, "identifying": None},
        {**clean, "entity": None},
        {**clean, "entity": []},
        {**clean, "entity": 1},
        {**clean, "reason": None},
        {**clean, "reason": False},
        {**clean, "reason": "line one\nline two"},
        {**clean, "reason": 'contains "quotes"'},
        {**clean, "extra": True},
        {**clean, "entity": "Unhandled target"},
        {**flagged, "entity": ""},
        {**flagged, "entity": "   "},
        {**flagged, "entity": "line one\rline two"},
    ]
    for reply in invalid_verifications:
        assert run_case([no_identifiers], [reply])[1] == "error: invalid_model_reply"

    split_steps = [{"text": "aaaaaaaa"}, {"text": "bbbbbbbb"}]
    assert run_case([no_identifiers, no_identifiers], [clean, clean], split_steps, 8)[1] == "clean"
    assert run_case([no_identifiers, {}], [], split_steps, 8)[1] != "clean"
    assert run_case([no_identifiers, no_identifiers], [clean, {}], split_steps, 8)[1] != "clean"
    assert (
        run_case([no_identifiers, no_identifiers], [clean, flagged], split_steps, 8)[1] != "clean"
    )
    assert (
        run_case(
            [{"identifiers": [{"value": "aaa\nbbb", "type": "CRED"}]}],
            [clean],
            [{"text": "aaa"}, {"text": "bbb"}],
        )[1]
        != "clean"
    )

    sensitive = "synthetic-private-reply-do-not-echo"
    for redactions, verifications in (
        ([RuntimeError(sensitive)], []),
        ([json.JSONDecodeError(sensitive, sensitive, 0)], []),
        ([no_identifiers], [RuntimeError(sensitive)]),
        ([no_identifiers], [json.JSONDecodeError(sensitive, sensitive, 0)]),
        ([no_identifiers], [{**flagged, "entity": sensitive, "reason": sensitive}]),
    ):
        verdict = run_case(redactions, verifications)[1]
        assert verdict != "clean" and sensitive not in verdict
    for duplicate in (
        '{"identifiers": [null], "identifiers": []}',
        '{"identifying": true, "identifying": false, "entity": "", "reason": "Synthetic."}',
    ):
        try:
            _parse_json(duplicate)
        except _InvalidReply:
            pass
        else:
            raise AssertionError("duplicate reply fields must not hide an invalid verdict")
    assert run_case([no_identifiers], [clean], [{"text": "  "}])[1] == "empty"
    print("self-test OK: deterministic masking; synthetic two-pass replies fail closed")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--in", dest="src", default="-", help="corpus JSONL from export_corpus.py")
    ap.add_argument("--out", default="-", help="redacted JSONL (training input)")
    ap.add_argument("--quarantine", default=None, help="JSONL for trajectories that failed verify")
    ap.add_argument("--limit", type=int, default=None, help="process at most N trajectories")
    ap.add_argument("--workers", type=int, default=4, help="trajectories in flight")
    ap.add_argument(
        "--window-workers", type=int, default=4, help="windows in flight per trajectory"
    )
    ap.add_argument("--window", type=int, default=24_000, help="characters per LLM window")
    ap.add_argument("--self-test", action="store_true", help="run offline checks and exit")
    args = ap.parse_args(argv)

    if args.self_test:
        return _self_test()

    cfg: dict[str, Any] = {
        "url": os.environ.get("DECEPTICON_LLM__PROXY_URL", ""),
        "key": os.environ.get("DECEPTICON_LLM__PROXY_API_KEY", ""),
        "model": os.environ.get("REDACT_MODEL", "auth/claude-haiku-4-5"),
        "window": args.window,
        "window_workers": args.window_workers,
    }
    if not cfg["url"] or not cfg["key"]:
        print(
            "error: set DECEPTICON_LLM__PROXY_URL and DECEPTICON_LLM__PROXY_API_KEY.",
            file=sys.stderr,
        )
        return 2

    src = sys.stdin if args.src == "-" else open(args.src, encoding="utf-8")  # noqa: SIM115
    try:
        trajectories = [json.loads(line) for line in src if line.strip()]
    finally:
        if src is not sys.stdin:
            src.close()
    if args.limit is not None:
        trajectories = trajectories[: args.limit]

    kept = dropped = 0
    reasons: dict[str, int] = {}
    with ExitStack() as outputs:
        try:
            out = (
                sys.stdout
                if args.out == "-"
                else outputs.enter_context(create_private_output(args.out))
            )
            quarantine = (
                outputs.enter_context(create_private_output(args.quarantine))
                if args.quarantine
                else None
            )
        except OSError:
            print(
                "error: cannot create output. Use new files in a private directory.",
                file=sys.stderr,
            )
            return 2
        with ThreadPoolExecutor(max_workers=args.workers) as pool:
            futures = {pool.submit(redact_trajectory, traj, cfg): traj for traj in trajectories}
            for done, fut in enumerate(as_completed(futures), 1):
                redacted, verdict = fut.result()
                if verdict == "clean":
                    out.write(json.dumps(redacted, ensure_ascii=False) + "\n")
                    kept += 1
                else:
                    dropped += 1
                    reasons[verdict.split(":")[0]] = reasons.get(verdict.split(":")[0], 0) + 1
                    if quarantine:
                        quarantine.write(
                            json.dumps(
                                {**redacted, "_quarantine_reason": verdict}, ensure_ascii=False
                            )
                            + "\n"
                        )
                out.flush()
                if quarantine:
                    quarantine.flush()
                if done % 10 == 0 or done == len(trajectories):
                    print(
                        f"  {done}/{len(trajectories)} — {kept} kept / {dropped} quarantined",
                        file=sys.stderr,
                        flush=True,
                    )

    total = kept + dropped
    rate = (100 * dropped / total) if total else 0
    print(f"{kept} kept, {dropped} quarantined ({rate:.1f}%) of {total}", file=sys.stderr)
    for reason, n in sorted(reasons.items(), key=lambda kv: -kv[1]):
        print(f"  {n:>4}  {reason}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
