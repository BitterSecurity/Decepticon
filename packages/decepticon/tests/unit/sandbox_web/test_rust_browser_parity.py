"""Keep the browser fallback and the bias check and their Rust ports on the same results.

``runtime/sandbox-web`` replays ``tests/fixtures/{executor,bias_check}.json``.
To record the results again, run
``python -m tests.unit.sandbox_web.test_rust_browser_parity`` from
``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import socket
import tempfile
from collections.abc import Iterator
from pathlib import Path
from typing import Any
from unittest import mock

import pytest

pytest.importorskip("curl_cffi")

from decepticon_sandbox.web import bias_check, executor, transport
from tests.rust_fixtures import read_fixture, write_fixture

_CRATE = Path(__file__).resolve().parents[5] / "runtime/sandbox-web"
_EXECUTOR = _CRATE / "tests/fixtures/executor.json"
_BIAS = _CRATE / "tests/fixtures/bias_check.json"
_FAKE_NODE = _CRATE / "tests/support/fake_node.sh"

_URL = "https://8.8.8.8/start?q=1"
_FINAL = "https://8.8.8.8/final"
_LONG = "x" * 3050 + "<article id='c'>한글 hi</article>"
_COOKIES = [
    {
        "name": "clearance",
        "value": "v",
        "domain": "8.8.8.8",
        "path": "/",
        "secure": True,
        "hostOnly": True,
    }
]


def _page(html: Any = _LONG, **changes: Any) -> str:
    page = {
        "html": html,
        "finalUrl": _FINAL,
        "status": 200,
        "cookies": [],
        "userAgent": "ua",
        "automation": "playwright",
    } | changes
    return json.dumps({key: value for key, value in page.items() if value != "<absent>"})


def _case(name: str, stdout: str = "", **settings: Any) -> dict[str, Any]:
    return {"name": name, "url": _URL, "profile_id": "unknown_challenge", "stdout": stdout} | (
        settings
    )


_CASES = [
    _case("selector found", _page(), selectors=["article#c", "main"]),
    _case("selector missing", _page(), selectors=["main"]),
    _case("no selector", _page()),
    _case("challenge page", _page("Just a moment...")),
    _case("tiny page", _page("<p>hi</p>")),
    _case("json page", _page('{"items": [1]}')),
    _case("json array page", _page("[]")),
    _case("not found", _page(status=404)),
    _case("rate limited", _page(status=429)),
    _case("status zero", _page(status=0)),
    _case("status null", _page(status=None)),
    _case("status text", _page(status=" 503 ")),
    _case("status fraction", _page(status=403.9)),
    _case("status true", _page(status=True)),
    _case("status words", _page(status="many")),
    _case("status list", _page(status=[1])),
    _case("no automation", _page(automation="")),
    _case("no user agent", _page(cookies=_COOKIES, userAgent=None)),
    _case("cookies", _page(cookies=_COOKIES)),
    _case("cookies of a suspect page", _page("[]", cookies=_COOKIES)),
    _case("cookies of a blocked page", _page(cookies=_COOKIES, status=503)),
    _case("cookies of a private page", _page(cookies=_COOKIES, finalUrl="http://10.0.0.1/")),
    _case("cookies out of scope", _page(cookies=_COOKIES), scope=["nowhere"]),
    _case("html missing", _page("<absent>")),
    _case("html null", _page(None)),
    _case("final url missing", _page(finalUrl="<absent>")),
    _case("final url empty", _page(finalUrl="")),
    _case("final url loopback", _page(finalUrl="http://127.0.0.1:9876/secret")),
    _case("final url mapped", _page(finalUrl="http://[::ffff:169.254.169.254]/")),
    _case("final url metadata", _page(finalUrl="http://169.254.169.254/latest/meta-data")),
    _case("final url file", _page(finalUrl="file:///etc/passwd")),
    _case("final url blank", _page(finalUrl="about:blank")),
    _case("final url without host", _page(finalUrl="https:///x")),
    _case("final url bad brackets", _page(finalUrl="https://[8.8.8.8/x")),
    _case("final host internal", _page(finalUrl="https://inside.test/x")),
    _case("final host public", _page(finalUrl="https://outside.test/x")),
    _case("final host unknown", _page(finalUrl="https://missing.test/x")),
    _case("final host unknown allowed", _page(finalUrl="https://missing.test/x"), fail_open=True),
    _case("half a surrogate hides nothing", _page("\ud83d", finalUrl="http://127.0.0.1/")),
    _case("escaped backslash", _page("\\ud83d \U0001f600" + _LONG)),
    _case("private allowed", _page(finalUrl="http://127.0.0.1/"), allow_private=True),
    _case("file while private allowed", _page(finalUrl="file:///x"), allow_private=True),
    _case("in scope", _page(), scope=["8.8.8.8"]),
    _case("out of scope", _page(finalUrl="https://8.8.4.4/x"), scope=["8.8.8.8"]),
    _case("blocked before scope", _page(finalUrl="http://127.0.0.1/8.8.8.8"), scope=["8.8.8.8"]),
    _case("raw html", _LONG + "\r\nline\rend"),
    _case("raw html from a private url", _LONG, url="http://127.0.0.1/x"),
    _case("raw html out of scope", _LONG, scope=["nowhere"]),
    _case("broken envelope", '{"html": '),
    _case("envelope with a tail", _page() + "tail"),
    _case("envelope after blanks", "\n  " + _page()),
    _case("nan in envelope", '{"html": "x", "finalUrl": "http://10.1.1.1/", "status": NaN}'),
    _case("no output"),
    _case("only stderr", stderr="warning"),
    _case("failure", "ignored", code=1, stderr="node boom\r\nnext"),
    _case("failure without message", "ignored", code=3),
    _case("long failure", code=1, stderr="é" * 400),
    _case("invalid bytes", stdout_hex="616263ff"),
    _case("cut bytes", stdout_hex="6162e282"),
    _case("wrong continuation", stdout_hex="61e28228"),
    _case("invalid stderr bytes", "fine", stderr_hex="c3"),
    _case("node missing", _page(), missing=["node"]),
    _case("npx missing", _page(), missing=["npx"]),
    _case("template missing", _page(), no_templates=True),
    _case("public web", _page(), public_web=True),
    _case("public web without node", _page(), public_web=True, missing=["node"]),
    _case("mobile device", _page(), device_class="mobile"),
    _case("desktop device", _page(), device_class="desktop"),
    _case("mobile forced", _page(), force="playwright_mobile_chrome", selectors=["#c"]),
    _case("legacy name", _page(), force="playwright_mcp"),
    _case("legacy mobile name", _page(), force="playwright_mcp_mobile"),
    _case("forced real on mobile", _page(), force="playwright_real_chrome", device_class="mobile"),
    _case("unknown executor", _page(), force="lynx"),
    _case("empty executor", _page(), force=""),
    _case("url without host", _page(), url="nothing"),
    _case("url in capitals", _page(), url="HTTPS://User@Shop.Example.COM:8443/x"),
    _case("url with a long host", _page(), url="https://" + "a" * 70 + ".example.com/"),
    _case("url with unicode host", _page(), url="https://예시.example.com/"),
    _case("url with bad port", _page(), url="https://example.com:x/"),
    _case("url with bad brackets", _page(), url="https://[x/"),
    _case("own profile directory", _page(), profile_dir="/profiles/one", timeout=31),
    *(
        _case(f"headless {value}", _page(), headless=value)
        for value in ("0", "false", "no", "1", "NO", "")
    ),
    *(
        _case(f"profile {name}", _page(), profile_id=name)
        for name in ("akamai_bot_manager", "cloudflare_turnstile", "f5_big_ip", "no_such_profile")
    ),
]
_ADDRESSES = {"inside.test": ["8.8.8.8", "10.0.0.7"], "outside.test": ["8.8.8.8"]}


def _lookup(host: str, port: int, **_: Any) -> list[Any]:
    if host not in _ADDRESSES:
        raise socket.gaierror("unknown host")
    return [(2, 1, 6, "", (address, port)) for address in _ADDRESSES[host]]


def _install(directory: Path, case: dict[str, Any]) -> None:
    for name in {"node", "npx"} - set(case.get("missing", [])):
        (directory / name).symlink_to(_FAKE_NODE)
    for name in ("stdout", "stderr"):
        raw = case.get(f"{name}_hex")
        content = bytes.fromhex(raw) if raw else case.get(name, "").encode()
        (directory / name).write_bytes(content)
    (directory / "code").write_text(str(case.get("code", 0)))


def _environment(directory: Path, case: dict[str, Any]) -> dict[str, str]:
    settings = {"PATH": str(directory)}
    if "headless" in case:
        settings["INSANE_HEADLESS"] = case["headless"]
    for name, variable in (
        ("allow_private", "INSANE_ALLOW_PRIVATE"),
        ("fail_open", "INSANE_RESOLVE_FAIL_OPEN"),
        ("public_web", "DECEPTICON_OPEN_WEB_SESSION"),
    ):
        if case.get(name):
            settings[variable] = "1"
    return settings


@contextlib.contextmanager
def _sandbox(case: dict[str, Any]) -> Iterator[tuple[Path, Path, mock.Mock]]:
    with tempfile.TemporaryDirectory() as raw:
        directory = Path(raw).resolve()
        templates = directory / "templates"
        templates.mkdir()
        if not case.get("no_templates"):
            for name in ("real", "mobile"):
                (templates / f"playwright_{name}_chrome.js").touch()
        _install(directory, case)
        with (
            mock.patch.dict(os.environ, _environment(directory, case), clear=True),
            mock.patch.object(executor, "TEMPLATES_DIR", str(templates)),
            mock.patch.object(tempfile, "tempdir", str(directory)),
            mock.patch.object(socket, "getaddrinfo", _lookup),
            mock.patch.object(transport.POOL, "inject_cookies") as inject,
        ):
            yield directory, templates, inject


def _invoke(case: dict[str, Any]) -> dict[str, Any]:
    scope = case.get("scope")
    try:
        attempt, html = executor.run_playwright_fallback(
            case["url"],
            profile_id=case["profile_id"],
            success_selectors=case.get("selectors"),
            device_class=case.get("device_class", "auto"),
            timeout=case.get("timeout", 90),
            profile_dir=case.get("profile_dir"),
            force_executor=case.get("force"),
            scope_check=scope and (lambda url: any(part in url for part in scope)),
        )
    except Exception as error:
        return {"raised": f"{type(error).__name__}:{error}"}
    result = attempt.to_dict()
    result.pop("elapsed_s")
    return {"attempt": result, "html": html}


def _run(case: dict[str, Any]) -> dict[str, Any]:
    with _sandbox(case) as (directory, templates, inject):
        result = _invoke(case)
        given = directory / "input"
        if given.exists():
            result["input"] = json.loads(given.read_text(encoding="utf-8"))
            result["argument"] = (directory / "argument").read_text(encoding="utf-8")
            assert (directory / "directory").read_text().strip() == str(templates)
        if inject.called:
            (host, identity, cookies), options = inject.call_args
            result["bridged"] = {"host": host, "identity": identity, "cookies": cookies} | options
        text = json.dumps(result).replace(str(directory), "<tmp>")
    return json.loads(text)


def _timed_out() -> list[Any]:
    with _sandbox(_case("slow", "late")) as (directory, _, _):
        (directory / "sleep").touch()
        return list(executor._run_node_template("playwright_real_chrome.js", {}, timeout=1))


_TREES: list[dict[str, Any]] = [
    {
        "name": "mixed tree",
        "root": "tree",
        "files": {
            "tree/leaky.py": 'TARGET = "https://acme-corp-internal.com/login"\n',
            "tree/ok.py": 'REFERER = "https://www.google.com/"\nEX = "http://example.com/x"\n',
            "tree/doc.py": 'URL = "https://acme.com/x"  # NOTE-BIAS-OK\nU = "b.org" # EXAMPLE-ONLY\n',
            "tree/brands.js": "// NAVER.COM\nx = 'www.Coupang.example.com' // NOTE-BIAS-OK\n당근\n",
            "tree/marks.md": "<!-- NOTE-BIAS-OK --> acme.kr\n# NOTE-BIAS-OK acme.kr\n",
            "tree/marks.yaml": "a: acme.net # EXAMPLE-ONLY\nb: acme.co.kr\n",
            "tree/marks.yml": "// EXAMPLE-ONLY acme.io\n",
            "tree/marks.ts": "// NOTE-BIAS-OK acme.io\n",
            "tree/marks.mjs": "shop.example.com x.example.org example.net a.example.net\n",
            "tree/UPPER.PY": "HTTPS://ACME.COM/PATH\n",
            "tree/skipped.txt": "acme.com",
            "tree/skipped.py.bak": "acme.com",
            "tree/bias_check.py": "acme.com coupang",
            "tree/.py": "acme.com",
            "tree/tests/case.py": "acme.com",
            "tree/node_modules/a/b.js": "acme.com",
            "tree/deep/tests/case.py": "acme.com",
            "tree/deep/er/z.py": "one.com two.com\n",
            "tree/deep/a.py": "example.com two.com\n",
        },
    },
    {
        "name": "lines",
        "root": "tree",
        "files": {
            "tree/breaks.py": "a\rb.com\r\nc\x0bd.com\x0ce\x1cf.com\x1dg\x1eh.com\x85i\u2028j.com\u2029k.com",
            "tree/spaces.py": "\x1f\u3000 a.com \u00a0\x1c\n",
            "tree/long.py": "가" * 118 + " acme.com tail\n",
            "tree/hosts.py": "http://\nhttps://a_b.c-d\nx.community\nx.comx\nx.com_\nx.com-\n한글.kr\n"
            "a.b.c.org.\nuser@acme.net\nhttps://localhost:80/a.com\nhttps://localhost/x.com/\n"
            "http://127.0.0.1/ http://127.0.0.2/\na.İO\na.ıo\na.\u212ar\nhttp\u017f://q\n.com\n",
        },
    },
    {
        "name": "bytes",
        "root": "tree",
        "files_hex": {"tree/bytes.py": b"ac\xffme.com\xe2\x82 x\nna\xc0ver.com\n".hex()},
    },
    {
        "name": "allowed router",
        "root": "sandbox_web",
        "files": {"sandbox_web/phase0.py": "acme.com", "sandbox_web/sub/phase0.py": "acme.com"},
    },
    {
        "name": "router seen from its directory",
        "root": "decepticon_sandbox/web",
        "files": {"decepticon_sandbox/web/phase0.py": "acme.com"},
    },
    {
        "name": "router seen from the package",
        "root": "decepticon_sandbox",
        "files": {"decepticon_sandbox/web/phase0.py": "acme.com"},
    },
    {"name": "clean", "root": "tree", "files": {"tree/a.py": "example.com\n"}},
    {"name": "strict", "root": "tree", "strict": True, "files": {"tree/a.py": "acme.com\n"}},
    {"name": "current directory", "root": ".", "files": {"a.py": "a.com\n", "b/c.py": "b.com\n"}},
    {"name": "dots in the root", "root": "./tree/./b/", "files": {"tree/b/a.py": "a.com\n"}},
    {"name": "missing root", "root": "nowhere", "files": {}},
    {"name": "file as root", "root": "a.py", "files": {"a.py": "acme.com"}},
    {
        "name": "links",
        "root": "tree",
        "files": {"tree/a.py": "a.com\n", "other/b.py": "b.com\n"},
        "links": {"tree/dir": "../other", "tree/file.py": "../other/b.py", "tree/gone.py": "no"},
    },
]


def _sorted_walk(top: Any) -> Iterator[Any]:
    """``os.walk`` in the order of the Rust port instead of the disk's."""
    for directory, directories, files in _WALK(top):
        directories.sort()
        yield directory, directories, sorted(files)


_WALK = os.walk


def _scan(tree: dict[str, Any]) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as raw, contextlib.chdir(raw):
        contents = {name: text.encode() for name, text in tree.get("files", {}).items()}
        contents |= {name: bytes.fromhex(raw) for name, raw in tree.get("files_hex", {}).items()}
        for name, content in contents.items():
            Path(name).parent.mkdir(parents=True, exist_ok=True)
            Path(name).write_bytes(content)
        for name, target in tree.get("links", {}).items():
            Path(name).symlink_to(target)
        out = io.StringIO()
        arguments = ["--root", tree["root"]] + (["--strict"] if tree.get("strict") else [])
        with mock.patch.object(os, "walk", _sorted_walk), contextlib.redirect_stdout(out):
            code = bias_check.main(arguments)
    return {"code": code, "stdout": out.getvalue()}


def _record_executor() -> dict[str, Any]:
    recorded = {
        "addresses": _ADDRESSES,
        "timeout": _timed_out(),
        "cases": [case | {"expected": _run(case)} for case in _CASES],
    }
    return json.loads(json.dumps(recorded))


def _record_bias() -> dict[str, Any]:
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        code = bias_check.main([])
    default = {"code": code, "scanned": out.getvalue().split(" under ")[0]}
    return {"default": default, "trees": [tree | {"expected": _scan(tree)} for tree in _TREES]}


@pytest.mark.parametrize(("path", "record"), [(_EXECUTOR, _record_executor), (_BIAS, _record_bias)])
def test_rust_fixture_matches_python(path: Path, record: Any) -> None:
    assert record() == read_fixture(path)


if __name__ == "__main__":
    write_fixture(_EXECUTOR, _record_executor())
    write_fixture(_BIAS, _record_bias())
