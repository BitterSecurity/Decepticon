"""Keep the Python code that starts LiteLLM and its Rust port on the same calls.

The Rust runtime replays ``runtime/quantum-agent/fixtures/parity-units/litellm.json``
and ``python_yaml.json``, and bundles the tables in ``assets/litellm_tables.json``.
To record again, run ``python -m tests.unit.llm.test_rust_litellm_parity`` from
``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import ast
import contextlib
import importlib.util
import io
import json
import os
import socket
import sys
import tempfile
import threading
import time
from collections.abc import Callable, Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import ModuleType
from typing import Any
from unittest import mock

import yaml

from tests.rust_fixtures import read_fixture, write_fixture

_ROOT = Path(__file__).resolve().parents[5]
_RUST = _ROOT / "runtime/quantum-agent"
_UNITS = _RUST / "fixtures/parity-units"
_TABLES = _RUST / "assets/litellm_tables.json"
#: Loopback, but not one of the names that the probe refuses.
_HOST = "127.0.0.2"


def _load(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(f"parity_{name}", _ROOT / f"config/{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


config = _load("litellm_dynamic_config")
ollama = _load("ollama_probe")
compose = _load("litellm_compose_start")


def _startup(replaced: dict[str, str]) -> dict[str, Any]:
    """The functions of ``litellm_startup.py``, which starts the proxy on import."""
    source = (_ROOT / "config/litellm_startup.py").read_text(encoding="utf-8")
    for old, new in replaced.items():
        assert old in source
        source = source.replace(old, new)
    tree = ast.parse(source)
    tree.body = [node for node in tree.body if isinstance(node, ast.FunctionDef)]
    names = vars(ollama) | vars(config)
    # The order of a Python set is random, so the models are sorted here.
    names |= {"collect_requested_models": lambda: sorted(config.collect_requested_models())}
    names |= {"Path": Path, "os": os, "sys": sys}
    exec(compile(tree, "litellm_startup.py", "exec"), names)
    return names


def tables() -> dict[str, Any]:
    return {
        "key_env": config.PROVIDER_API_KEY_ENV,
        "key_env_aliases": config.PROVIDER_KEY_ENV_ALIASES,
        "gateways": config.OPENAI_COMPAT_GATEWAYS,
        "extra_params": config.PROVIDER_EXTRA_PARAMS,
        "no_api_key": sorted(config._NO_API_KEY_PROVIDERS),
        "oauth_rejected": sorted(config._OAUTH_REJECTED_PROVIDERS),
        "subscription_prefixes": sorted(config._SUBSCRIPTION_PROVIDER_PREFIXES),
        "allowed": sorted(config.ALLOWED_DYNAMIC_PROVIDERS),
        "opencode_go_headers": config.OPENCODE_GO_SESSION_HEADERS,
        "subscriptions": {
            flag: {
                "routes": [config._with_shadow_pricing(route) for route in routes],
                "fallbacks": config._SUBSCRIPTION_FALLBACKS.get(flag, []),
            }
            for flag, routes in config._SUBSCRIPTION_ROUTES.items()
        },
    }


def _config(case: dict[str, Any], shared: dict[str, Any], root: Path) -> dict[str, Any]:
    base, catalog = root / "base.yaml", root / "catalog.json"
    output = root / "private/config.yaml"
    text = case["base"]
    if text is not None:
        base.write_text(shared["bases"].get(text, text), encoding="utf-8")
    catalog.write_text(json.dumps(shared["catalog"]), encoding="utf-8")
    startup = _startup(
        {
            "/tmp/decepticon-litellm/config.generated.yaml": str(output),
            "/app/config.yaml": str(root / case.get("default", "absent.yaml")),
        }
    )
    argv = ["program", *(arg.replace("<dir>", str(root)) for arg in case["args"])]
    stdout = io.StringIO()
    try:
        with (
            mock.patch.dict(os.environ, case["env"], clear=True),
            mock.patch.object(config, "_CURRENT_MODEL_CATALOG", catalog),
            mock.patch.object(sys, "argv", argv),
            contextlib.redirect_stdout(stdout),
        ):
            startup["_replace_config_arg"]()
            args = [arg.replace(str(root), "<dir>") for arg in sys.argv[1:]]
    except Exception as error:  # the recorded result is the error
        message = str(error).replace(str(root), "<dir>")
        # The two parsers word their complaints differently.
        message = message.partition("is not valid YAML: ")
        return {"error": f"{type(error).__name__}: {message[0]}{message[1]}"}
    return {
        "args": args,
        "stdout": stdout.getvalue(),
        "config": output.read_text(encoding="utf-8") if output.exists() else None,
    }


def _entry(model: str, env: dict[str, str]) -> Any:
    try:
        with mock.patch.dict(os.environ, env, clear=True):
            return config.build_model_entry(model)
    except ValueError as error:
        return f"ValueError: {error}"


@contextlib.contextmanager
def _server(replies: dict[str, Any], log: list[Any]) -> Iterator[int]:
    class Handler(BaseHTTPRequestHandler):
        def _reply(self) -> None:
            body = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode()
            names = ("Authorization", "Content-Type")
            log.append([self.command, self.path, [self.headers.get(name) for name in names], body])
            reply = replies[self.path]
            if reply == "close":
                return
            if reply == "wait":
                time.sleep(4)
                return
            status, reason, headers, text = reply
            self.send_response(status, reason)
            for name, value in ({"Content-Length": str(len(text.encode()))} | headers).items():
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(text.encode())

        do_GET = do_POST = _reply

        def log_message(self, format: str, *args: Any) -> None:
            pass

    server = ThreadingHTTPServer((_HOST, 0), Handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield server.server_address[1]
    finally:
        server.shutdown()
        server.server_close()


def _closed_port() -> int:
    with socket.socket() as free:
        free.bind((_HOST, 0))
        return free.getsockname()[1]


def _probe(case: dict[str, Any]) -> dict[str, Any]:
    log: list[Any] = []
    stdout = io.StringIO()
    with _server(case["replies"], log) as port:
        hosts = {"<server>": f"{_HOST}:{port}", "<closed>": f"{_HOST}:{_closed_port()}"}

        def fill(text: str) -> str:
            for name, host in hosts.items():
                text = text.replace(name, host)
            return text

        env = {name: fill(value) for name, value in case["env"].items()}
        startup = _startup({})
        with (
            mock.patch.dict(os.environ, env, clear=True),
            mock.patch.object(ollama, "_running_in_wsl2", lambda: case.get("wsl", False)),
            contextlib.redirect_stdout(stdout),
        ):
            startup["_probe_ollama_if_configured"]()
        printed = stdout.getvalue()
        for name, host in hosts.items():
            printed = printed.replace(host, name)
    return {"stdout": printed, "log": log}


def _user(text: str) -> Any:
    try:
        return compose.parse_runtime_user(text)
    except SystemExit as error:
        return str(error)


def _home(case: dict[str, Any], root: Path) -> dict[str, Any]:
    for name, mode in case["directories"].items():
        (root / name).mkdir()
        (root / name).chmod(mode)
    for name, text in case["files"].items():
        (root / name).write_text(text, encoding="utf-8")
    for name, target in case["links"].items():
        (root / name).symlink_to(root / target)
    env = {name: value.replace("<dir>", str(root)) for name, value in case["env"].items()}
    try:
        with mock.patch.dict(os.environ, env, clear=True):
            compose.prepare_home()
            compose.require_readable_credentials()
            home = os.environ["HOME"]
    except SystemExit as error:
        return {"error": str(error)}
    mode = f"{Path(home).stat().st_mode & 0o777:o}"
    return {"home": home.replace(str(root), "<dir>"), "mode": mode}


def _egress() -> str:
    with _server({}, []) as port:
        closed = _closed_port()
        startup = _startup(
            {
                '("api.anthropic.com", 443)': f'("{_HOST}", {port})',
                '("platform.claude.com", 443)': f'("{_HOST}", {closed})',
            }
        )
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            startup["_egress_probe"]()
    assert str(port) not in stderr.getvalue()
    return stderr.getvalue().replace(str(closed), "<closed>")


def _in_directory(record: Callable[..., Any], *args: Any) -> Any:
    with tempfile.TemporaryDirectory() as root:
        return record(*args, Path(root).resolve())


def replay(recorded: dict[str, Any]) -> dict[str, Any]:
    return recorded | {
        "configs": [
            case | {"expected": _in_directory(_config, case, recorded)}
            for case in recorded["configs"]
        ],
        "entries": [
            case | {"expected": _entry(case["model"], case["env"])} for case in recorded["entries"]
        ],
        "probes": [case | {"expected": _probe(case)} for case in recorded["probes"]],
        "users": {text: _user(text) for text in recorded["users"]},
        "homes": [case | {"expected": _in_directory(_home, case)} for case in recorded["homes"]],
        "egress": _egress(),
    }


def _reload(text: str) -> dict[str, Any]:
    try:
        loaded = yaml.safe_load(text)
    except (yaml.YAMLError, ValueError):
        return {"refused": True}
    return {"dumped": yaml.safe_dump({"value": loaded}, sort_keys=False)}


def replay_yaml(recorded: dict[str, Any]) -> dict[str, Any]:
    return {
        "loaded": {text: _reload(text) for text in recorded["loaded"]},
        "dumped": [
            {"value": case["value"], "text": yaml.safe_dump(case["value"], sort_keys=False)}
            for case in recorded["dumped"]
        ],
    }


def _plain(value: Any) -> Any:
    return json.loads(json.dumps(value))


def test_python_matches_the_recorded_calls() -> None:
    recorded = read_fixture(_UNITS / "litellm.json")
    assert _plain(replay(recorded)) == recorded


def test_yaml_matches_the_recorded_documents() -> None:
    recorded = read_fixture(_UNITS / "python_yaml.json")
    assert replay_yaml(recorded) == recorded


def test_the_bundled_tables_are_current() -> None:
    bundled = _TABLES.read_text(encoding="utf-8")
    assert json.dumps(tables(), indent=1, ensure_ascii=False) + "\n" == bundled


if __name__ == "__main__":
    _TABLES.write_text(json.dumps(tables(), indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    write_fixture(_UNITS / "litellm.json", replay(read_fixture(_UNITS / "litellm.json")))
    write_fixture(
        _UNITS / "python_yaml.json", replay_yaml(read_fixture(_UNITS / "python_yaml.json"))
    )
