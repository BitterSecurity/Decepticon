"""Keep the Python Skillogy builder and service and their Rust ports on the same calls.

The Rust runtime replays ``runtime/quantum-agent/fixtures/parity-units/skillogy_*.json``.
To record results again, run ``python -m tests.unit.skillogy.test_rust_skillogy_parity``
from ``packages/decepticon`` and update the Rust port until its replay passes.
"""

from __future__ import annotations

import contextlib
import io
import json
import tempfile
from collections.abc import Callable
from pathlib import Path
from typing import Any
from unittest import mock

import pytest

from decepticon.skillogy.builder import cli, seeds
from decepticon.skillogy.builder.emit import emit_cypher
from decepticon.skillogy.builder.seeds_to_graph import emit_all_seed_records

_RUST = Path(__file__).resolve().parents[5] / "runtime/quantum-agent"
_FIXTURES = _RUST / "fixtures/parity-units"


def _without_seeds(dump: str) -> str:
    """Drop the statements that every dump has, to keep the recorded file small."""
    seeded = set(emit_cypher(*emit_all_seed_records()).split(";\n")[1:])
    return ";\n".join(part for part in dump.split(";\n") if part not in seeded)


def _builder(case: dict[str, Any], root: Path) -> dict[str, Any]:
    argv = [item.replace("<workspace>", str(root)) for item in case["argv"]]
    stdout, stderr = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
        try:
            result: dict[str, Any] = {"exit": int(cli.main(argv))}
        except SystemExit as error:  # argparse; its usage text names the Python module
            return {"exit": error.code}
        except json.JSONDecodeError:
            return {"raises": "JSONDecodeError"}
        except Exception as error:  # the recorded result is the error
            message = str(error).replace(str(root), "<workspace>")
            return {"raises": type(error).__name__, "message": message}
    out = root / "out.cypher"
    return result | {
        "stdout": stdout.getvalue().replace(str(root), "<workspace>"),
        "stderr": stderr.getvalue().replace(str(root), "<workspace>"),
        "cypher": _without_seeds(out.read_text(encoding="utf-8")) if out.exists() else None,
    }


def _seeds(case: dict[str, Any], root: Path) -> dict[str, Any]:
    names = {"phases": "PHASES_YAML", "asset_types": "ASSET_TYPES_YAML", "mocs": "MOC_YAML"}
    path = root / "seed.yaml"
    path.write_text(case["yaml"], encoding="utf-8")
    try:
        with mock.patch.object(seeds, names[case["file"]], path):
            loaded = getattr(seeds, f"load_{case['file']}")()
    except Exception as error:  # the recorded result is the error
        return {"raises": type(error).__name__, "message": str(error).replace(str(path), "seed")}
    return {"names": [entry.name for entry in loaded]}


_RUNNERS: dict[str, Callable[[dict[str, Any], Path], dict[str, Any]]] = {
    "builder": _builder,
    "seeds": _seeds,
}


def _load(group: str) -> dict[str, Any]:
    return json.loads((_FIXTURES / f"skillogy_{group}.json").read_text(encoding="utf-8"))


def _run(group: str, case: dict[str, Any], root: Path) -> dict[str, Any]:
    for name, text in case.get("files", {}).items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(text.encode())
    return _RUNNERS[group](case, root)


@pytest.mark.parametrize(
    ("group", "index"),
    [
        pytest.param(group, index, id=f"{group}: {case['name']}")
        for group in _RUNNERS
        for index, case in enumerate(_load(group)["cases"])
    ],
)
def test_python_still_gives_the_recorded_result(group: str, index: int, tmp_path: Path) -> None:
    case = _load(group)["cases"][index]
    assert _run(group, case, tmp_path) == case["expected"]


def _record(group: str) -> None:
    recorded = _load(group)
    for case in recorded["cases"]:
        with tempfile.TemporaryDirectory() as directory:
            case["expected"] = _run(group, case, Path(directory))
    (_FIXTURES / f"skillogy_{group}.json").write_text(
        json.dumps(recorded, indent=1, ensure_ascii=False) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    for name in _RUNNERS:
        _record(name)
