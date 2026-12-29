#!/usr/bin/env python3
"""Fail unless GOAL.md termination conditions are met by the installed product.

Rerun from the repository root:

    python3 scripts/goal_self_check.py --out /tmp/goal-self-check-run

The script records every command. A missing measurement, a host limit, or a
documentation edit is not a pass. It never pulls or starts a local model.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

DUMMY_SECRETS = {
    "LITELLM_MASTER_KEY": "goal-self-check-master-key",
    "LITELLM_SALT_KEY": "goal-self-check-salt-key",
    "POSTGRES_PASSWORD": "goal-self-check-postgres",
    "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX": "11" * 32,
    "QUANTUM_CRON_AUTH_KEY_HEX": "33" * 32,
    "NEO4J_PASSWORD": "goal-self-check-neo4j",
    "BHCE_POSTGRES_PASSWORD": "goal-self-check-bhce-postgres",
    "BHCE_NEO4J_PASSWORD": "goal-self-check-bhce-neo4j",
    "BHCE_DEFAULT_ADMIN_PASSWORD": "goal-self-check-bhce-admin",
    "BHCE_JWT_SIGNING_KEY": "goal-self-check-bhce-jwt",
}
RELEASE_API = "https://api.github.com/repos/BitterSecurity/Decepticon/releases/latest"
PUBLIC_INSTALLER = "https://decepticon.red/install"
LOCAL_MODEL_MARKERS = (
    "ollama serve",
    "ollama pull",
    "llama-server",
    "lmstudio",
    "llamacpp",
)
Result = dict[str, Any]


def text_of(value: object) -> str:
    if value is None:
        return ""
    if isinstance(value, list):
        return " ".join(text_of(item) for item in value)
    if isinstance(value, dict):
        return " ".join(f"{key}={text_of(item)}" for key, item in value.items())
    return str(value)


def command_tokens(command: object) -> list[str]:
    if isinstance(command, list):
        tokens: list[str] = []
        for item in command:
            tokens.extend(command_tokens(item))
        return tokens
    text = text_of(command).strip()
    if not text:
        return []
    return text.replace(";", " ").replace("|", " ").split()


def execution_kind(image: object, command: object) -> str:
    image_text = text_of(image).lower()
    command_text = text_of(command).lower()
    if "langgraph dev" in command_text or "decepticon-langgraph" in image_text:
        return "python-langgraph"
    if "decepticon-quantum-server" in command_text:
        return "quantum"
    return "unknown"


def token_basename(token: str) -> str:
    return token.rsplit("/", 1)[-1]


def resumer_uses_python(tokens: list[str]) -> bool:
    for token in tokens:
        name = token_basename(token)
        if name in {"python", "python3"} or name.startswith("python3."):
            return True
        if name.endswith(".py"):
            return True
    return False


def resumer_is_quantum(image: object, command: object, entrypoint: object = None) -> bool:
    image_text = text_of(image).lower()
    tokens = [token.lower() for token in command_tokens(entrypoint) + command_tokens(command)]
    if "decepticon-langgraph" in image_text or "decepticon-quantum-agent" not in image_text:
        return False
    if resumer_uses_python(tokens):
        return False
    return any(token_basename(token) == "decepticon-time-window-resume" for token in tokens)


def resumer_is_legacy(image: object, command: object, entrypoint: object = None) -> bool:
    return not resumer_is_quantum(image, command, entrypoint)


def default_runtime_kind(services: dict[str, Any]) -> str:
    python_services = [
        name
        for name, spec in services.items()
        if execution_kind(spec.get("image"), spec.get("command")) == "python-langgraph"
    ]
    if python_services:
        return "python-langgraph"
    cli_env = (services.get("cli") or {}).get("environment") or {}
    api = text_of(cli_env.get("DECEPTICON_API_URL")) if isinstance(cli_env, dict) else ""
    host = api_host(api)
    agent = services.get(host) or {}
    return execution_kind(agent.get("image"), agent.get("command"))


def api_host(url: str) -> str:
    parsed = urlparse(url)
    return (parsed.hostname or "").strip()


def is_github_api_url(url: str) -> bool:
    return urlparse(url).hostname == "api.github.com"


def postgres_servers(services: dict[str, Any]) -> list[str]:
    names: list[str] = []
    for name, spec in services.items():
        image = text_of(spec.get("image")).lower()
        command = text_of(spec.get("command")).lower()
        if image.startswith("postgres") and command.split(" ", 1)[0] == "postgres":
            names.append(name)
    return sorted(names)


def desktop_assets(asset_names: list[str]) -> dict[str, list[str]]:
    lowered = [(name, name.lower()) for name in asset_names]
    windows = [
        name
        for name, low in lowered
        if "desktop" in low and (low.endswith(".exe") or "windows" in low or "nsis" in low)
    ]
    macos = [
        name
        for name, low in lowered
        if "desktop" in low and (low.endswith(".dmg") or "macos" in low or low.endswith(".app"))
    ]
    return {"windows": windows, "macos": macos}


def overall_verdict(results: list[Result]) -> str:
    if any(item["verdict"] != "pass" for item in results if item.get("required", True)):
        return "fail"
    return "pass"


def unmet_required_conditions(results: list[Result], wanted: set[str]) -> list[str]:
    return [
        item["condition"]
        for item in results
        if item.get("required", True) and item["verdict"] != "pass" and item["condition"] in wanted
    ]


class Runner:
    def __init__(self, root: Path, out: Path) -> None:
        self.root = root
        self.out = out
        self.log_path = out / "commands.log"
        self.results: list[Result] = []
        self.env = os.environ.copy()
        self.env.update(DUMMY_SECRETS)

    def log(self, line: str) -> None:
        with self.log_path.open("a", encoding="utf-8") as handle:
            handle.write(line.rstrip() + "\n")

    def run(
        self,
        command: list[str],
        *,
        cwd: Path | None = None,
        env: dict[str, str] | None = None,
        timeout: int = 120,
    ) -> subprocess.CompletedProcess[str]:
        rendered = " ".join(command)
        lowered = rendered.lower()
        if any(marker in lowered for marker in LOCAL_MODEL_MARKERS):
            raise RuntimeError(f"refusing local-model command: {rendered}")
        self.log(f"$ {rendered}")
        completed = subprocess.run(
            command,
            cwd=cwd or self.root,
            env=env or self.env,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
        self.log(f"exit {completed.returncode}")
        if completed.stdout:
            self.log(completed.stdout.rstrip())
        if completed.stderr:
            self.log(completed.stderr.rstrip())
        return completed

    def fetch(self, url: str, dest: Path) -> None:
        self.log(f"$ GET {url} -> {dest}")
        request = urllib.request.Request(
            url,
            headers={
                "User-Agent": "decepticon-goal-self-check",
                "Accept": "application/vnd.github+json",
            },
        )
        token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
        if token and is_github_api_url(url):
            request.add_unredirected_header("Authorization", f"Bearer {token}")
        with urllib.request.urlopen(request, timeout=60) as response:
            dest.write_bytes(response.read())
        self.log(f"wrote {dest.stat().st_size} bytes")

    def add(
        self,
        check_id: str,
        condition: str,
        verdict: str,
        reason: str,
        *,
        command: list[str] | None = None,
        exit_code: int | None = None,
        stdout: str = "",
        required: bool = True,
    ) -> None:
        self.results.append(
            {
                "id": check_id,
                "condition": condition,
                "verdict": verdict,
                "reason": reason,
                "command": command or [],
                "exit_code": exit_code,
                "stdout": stdout[-4000:],
                "required": required,
            }
        )


def render_compose(
    runner: Runner,
    files: list[str],
    extra_env: dict[str, str] | None = None,
    cwd: Path | None = None,
) -> dict[str, Any]:
    env = runner.env.copy()
    if extra_env:
        env.update(extra_env)
    command = ["docker", "compose"]
    for name in files:
        command.extend(["-f", name])
    command.extend(["--profile", "cli", "--profile", "openshell", "config", "--format", "json"])
    completed = runner.run(command, env=env, cwd=cwd)
    if completed.returncode != 0:
        raise RuntimeError(completed.stderr or completed.stdout or "compose render failed")
    return json.loads(completed.stdout)


def check_identity(runner: Runner) -> tuple[str, str]:
    head = runner.run(["git", "rev-parse", "HEAD"])
    runner.run(["git", "fetch", "origin", "main"])
    origin = runner.run(["git", "rev-parse", "origin/main"])
    sha = head.stdout.strip()
    main = origin.stdout.strip()
    runner.add(
        "head-sha",
        "5",
        "pass" if head.returncode == 0 and sha else "error",
        f"HEAD {sha or 'missing'}",
        command=["git", "rev-parse", "HEAD"],
        exit_code=head.returncode,
        stdout=sha,
        required=False,
    )
    same = sha == main and bool(sha)
    runner.add(
        "head-is-origin-main",
        "5",
        "pass" if same else "fail",
        "HEAD matches origin/main" if same else f"HEAD {sha} is not origin/main {main}",
        command=["git", "rev-parse", "origin/main"],
        exit_code=origin.returncode,
        stdout=main,
    )
    return sha, main


def check_default_runtime(runner: Runner) -> str:
    try:
        rendered = render_compose(runner, ["docker-compose.yml"])
    except (RuntimeError, json.JSONDecodeError) as exc:
        runner.add("default-compose-render", "1", "error", str(exc))
        return "unknown"
    services = rendered.get("services") or {}
    python_services = [
        name
        for name, spec in services.items()
        if execution_kind(spec.get("image"), spec.get("command")) == "python-langgraph"
    ]
    cli_env = (services.get("cli") or {}).get("environment") or {}
    api = text_of(cli_env.get("DECEPTICON_API_URL")) if isinstance(cli_env, dict) else ""
    host = api_host(api)
    agent = services.get(host) or {}
    kind = default_runtime_kind(services)
    runner.add(
        "default-agent-process",
        "1",
        "pass" if kind == "quantum" else "fail",
        f"default agent process is {kind}: image={text_of(agent.get('image'))}; python services={python_services or 'none'}",
        command=["docker", "compose", "-f", "docker-compose.yml", "config"],
        stdout=text_of(agent.get("command")),
    )
    runner.add(
        "legacy-python-agent-removed",
        "2",
        "pass" if kind == "quantum" else "fail",
        "default path still starts Python LangGraph"
        if kind != "quantum"
        else "default path starts Quantum",
        stdout=text_of(agent.get("image")),
    )
    resumer = services.get("time-window-resumer") or {}
    python_resume = bool(resumer) and resumer_is_legacy(
        resumer.get("image"),
        resumer.get("command"),
        resumer.get("entrypoint"),
    )
    runner.add(
        "python-resumer-removed",
        "2",
        "fail" if python_resume else "pass",
        "time-window-resumer still uses a LangGraph image or Python interpreter"
        if python_resume
        else "no LangGraph or Python resumer process is rendered",
        stdout=json.dumps(
            {
                "image": resumer.get("image"),
                "entrypoint": resumer.get("entrypoint"),
                "command": resumer.get("command"),
            }
        ),
    )
    servers = postgres_servers(services)
    runner.add(
        "one-postgres-default",
        "shared",
        "pass" if servers == ["postgres"] else "fail",
        f"default Postgres servers: {servers or 'none'}",
        stdout=json.dumps(servers),
    )
    target = services.get(host) or {}
    client_kind = execution_kind(target.get("image"), target.get("command")) if host else "unknown"
    runner.add(
        "cli-client-runtime",
        "shared",
        "pass" if client_kind == "quantum" else "fail",
        f"CLI API {api or 'missing'} talks to {client_kind}",
        stdout=api,
    )
    return kind


def check_quantum_overlay_postgres(runner: Runner) -> None:
    extra = {
        "DECEPTICON_QUANTUM_UID": str(os.getuid()),
        "DECEPTICON_QUANTUM_GID": str(os.getgid()),
        "DECEPTICON_QUANTUM_MODEL": "goal-self-check",
    }
    try:
        rendered = render_compose(
            runner,
            ["docker-compose.yml", "docker-compose.quantum.yml"],
            extra,
        )
    except (RuntimeError, json.JSONDecodeError) as exc:
        runner.add("quantum-overlay-render", "shared", "error", str(exc))
        return
    servers = postgres_servers(rendered.get("services") or {})
    runner.add(
        "one-postgres-quantum-overlay",
        "shared",
        "pass" if servers == ["postgres"] else "fail",
        f"Quantum overlay Postgres servers: {servers or 'none'}",
        stdout=json.dumps(servers),
    )


def check_public_install(runner: Runner) -> None:
    work = Path(tempfile.mkdtemp(prefix="goal-self-check-install-", dir=runner.out))
    installer = work / "install.sh"
    try:
        runner.fetch(PUBLIC_INSTALLER, installer)
    except OSError as exc:
        runner.add("public-installer-download", "1", "error", str(exc))
        return
    home = work / "home"
    product = work / "product"
    home.mkdir()
    product.mkdir()
    env = runner.env.copy()
    env.update(
        {
            "HOME": str(home),
            "DECEPTICON_HOME": str(product),
            "SKIP_PULL": "true",
        }
    )
    first = runner.run(["bash", str(installer)], env=env, timeout=180)
    compose = product / "docker-compose.yml"
    kind = "unknown"
    render_error = ""
    env_file = product / ".env"
    if not env_file.exists():
        env_file.write_text("", encoding="utf-8")
    if compose.is_file():
        try:
            rendered = render_compose(
                runner,
                [str(compose)],
                cwd=product,
            )
            kind = default_runtime_kind(rendered.get("services") or {})
        except (RuntimeError, json.JSONDecodeError) as exc:
            render_error = str(exc)
            kind = "unknown"
    runner.add(
        "public-fresh-install",
        "1",
        "pass" if first.returncode == 0 and kind == "quantum" else "fail",
        "public installer did not produce a Quantum default stack"
        if kind != "quantum"
        else "public installer produced a Quantum default stack",
        command=["bash", str(installer)],
        exit_code=first.returncode,
        stdout=(render_error or first.stdout)[-2000:],
    )
    desktop_present = any(product.rglob("*desktop*")) or any(home.rglob("*Desktop*"))
    runner.add(
        "public-install-desktop-artifact",
        "desktop",
        "pass" if desktop_present else "fail",
        "public install contains a desktop artifact"
        if desktop_present
        else "public installer ships no desktop artifact",
    )
    marker = product / "goal-self-check-marker"
    marker.write_text("keep-me\n", encoding="utf-8")
    second = runner.run(["bash", str(installer)], env=env, timeout=180)
    kept = marker.is_file() and marker.read_text(encoding="utf-8") == "keep-me\n"
    runner.add(
        "public-upgrade-keeps-data",
        "1",
        "pass" if second.returncode == 0 and kept and kind == "quantum" else "fail",
        "upgrade kept the marker and the Quantum path"
        if kept and kind == "quantum"
        else (
            "upgrade lost the marker file"
            if not kept
            else "upgrade kept the marker, but the default path is not Quantum"
        ),
        command=["bash", str(installer)],
        exit_code=second.returncode,
        stdout=second.stdout[-2000:],
    )


def check_release_artifacts(runner: Runner) -> None:
    dest = runner.out / "latest-release.json"
    try:
        runner.fetch(RELEASE_API, dest)
        payload = json.loads(dest.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        runner.add("latest-release", "1", "error", str(exc))
        return
    tag = str(payload.get("tag_name") or "")
    assets = [str(item.get("name") or "") for item in payload.get("assets") or []]
    runner.add(
        "latest-release-recorded",
        "1",
        "pass" if tag else "error",
        f"latest release {tag or 'missing'}",
        stdout=json.dumps({"tag": tag, "assets": assets}),
        required=False,
    )
    digest_url = ""
    for item in payload.get("assets") or []:
        if item.get("name") == "image-digests.txt":
            digest_url = str(item.get("browser_download_url") or "")
    digest_text = ""
    if digest_url:
        digest_path = runner.out / "image-digests.txt"
        try:
            runner.fetch(digest_url, digest_path)
            digest_text = digest_path.read_text(encoding="utf-8")
        except OSError as exc:
            runner.add("release-image-digests", "1", "error", str(exc))
            digest_text = ""
    quantum_image = "quantum" in digest_text.lower()
    langgraph_image = "decepticon-langgraph" in digest_text
    runner.add(
        "release-runtime-images",
        "1",
        "pass" if digest_text and quantum_image and not langgraph_image else "fail",
        "release images still ship LangGraph or omit Quantum"
        if not (digest_text and quantum_image and not langgraph_image)
        else "release images ship Quantum and no LangGraph image",
        stdout=digest_text,
    )
    desktop = desktop_assets(assets)
    runner.add(
        "release-desktop-windows",
        "desktop",
        "pass" if desktop["windows"] else "fail",
        f"Windows desktop assets: {desktop['windows'] or 'none'}",
        stdout=json.dumps(desktop["windows"]),
    )
    runner.add(
        "release-desktop-macos",
        "desktop",
        "pass" if desktop["macos"] else "fail",
        f"macOS desktop assets: {desktop['macos'] or 'none'}",
        stdout=json.dumps(desktop["macos"]),
    )


def check_live_use(runner: Runner, kind: str) -> None:
    if kind != "quantum":
        reason = (
            "supported CLI, TUI, MCP, and desktop flows were not re-run on Quantum "
            f"because the default process is {kind}"
        )
        runner.add("live-supported-flows", "3", "fail", reason)
        runner.add("live-client-processes", "shared", "fail", reason)
        return
    model_url = os.environ.get("DECEPTICON_QUANTUM_MODEL_BASE_URL", "")
    model_key = os.environ.get("DECEPTICON_QUANTUM_MODEL_KEY_FILE", "")
    if not model_url or not model_key:
        runner.add(
            "live-supported-flows",
            "3",
            "error",
            "Quantum path needs an approved non-local model route; none was configured",
        )
        return
    runner.add(
        "live-supported-flows",
        "3",
        "error",
        "Quantum default path is present, but this run did not complete the live flow matrix",
    )


def check_performance(runner: Runner, kind: str, evidence: Path | None) -> None:
    if kind != "quantum":
        runner.add(
            "product-performance",
            "4",
            "fail",
            f"no product comparison: default process is {kind}, so a substitute number was not measured",
            required=False,
        )
        return
    if evidence is None or not evidence.is_dir():
        runner.add(
            "product-performance",
            "4",
            "fail",
            "no raw paired product-runtime evidence directory was supplied",
            required=False,
        )
        return
    runner.add(
        "product-performance",
        "4",
        "fail",
        f"evidence directory {evidence} was not accepted as a GOAL.md paired comparison",
        required=False,
    )


def check_desktop_host(runner: Runner) -> None:
    system = platform.system()
    runner.add(
        "desktop-native-host",
        "desktop",
        "error",
        f"this host is {system}; Windows and macOS package launch was not run here",
        command=["uname", "-s"],
        stdout=system,
    )


def check_open_prs(runner: Runner) -> None:
    if shutil.which("gh") is None:
        runner.add(
            "open-pr-count",
            "5",
            "pass",
            "gh is unavailable; open PR count was not used as a pass condition",
            required=False,
        )
        return
    completed = runner.run(
        [
            "gh",
            "pr",
            "list",
            "--repo",
            "BitterSecurity/Decepticon",
            "--state",
            "open",
            "--limit",
            "200",
            "--json",
            "number",
        ]
    )
    count = "unknown"
    if completed.returncode == 0:
        try:
            count = str(len(json.loads(completed.stdout)))
        except json.JSONDecodeError:
            count = "unreadable"
    runner.add(
        "open-pr-count",
        "5",
        "pass" if completed.returncode == 0 else "error",
        f"open PR count {count}; clearing every PR is not the goal",
        command=["gh", "pr", "list"],
        exit_code=completed.returncode,
        stdout=completed.stdout,
        required=False,
    )


def write_reports(runner: Runner, sha: str) -> str:
    verdict = overall_verdict(runner.results)
    report = {
        "sha": sha,
        "verdict": verdict,
        "local_model": "not started",
        "results": runner.results,
    }
    (runner.out / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    lines = [
        f"# Goal self-check {sha}",
        "",
        f"Verdict: {verdict}",
        "Local model: not started",
        "",
    ]
    for item in runner.results:
        lines.append(
            f"- `{item['id']}` condition {item['condition']}: {item['verdict']}. {item['reason']}"
        )
    (runner.out / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    command_lines = [
        line.lower()
        for line in runner.log_path.read_text(encoding="utf-8").splitlines()
        if line.startswith("$ ")
    ]
    if any(marker in line for line in command_lines for marker in LOCAL_MODEL_MARKERS):
        raise RuntimeError("commands.log contains a local-model command")
    return verdict


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, default=None)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv if argv is not None else sys.argv[1:])
    root = args.root.resolve()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    runner = Runner(root, out)
    runner.log("local_model: not started")
    sha, _main = check_identity(runner)
    kind = check_default_runtime(runner)
    check_quantum_overlay_postgres(runner)
    check_public_install(runner)
    check_release_artifacts(runner)
    check_live_use(runner, kind)
    check_performance(runner, kind, args.evidence)
    check_desktop_host(runner)
    check_open_prs(runner)
    unmet = unmet_required_conditions(runner.results, {"1", "2", "3"})
    runner.add(
        "conditions-1-to-3",
        "5",
        "fail" if unmet else "pass",
        "GOAL.md conditions 1-3 are unmet" if unmet else "GOAL.md conditions 1-3 passed",
        stdout=",".join(sorted(set(unmet))),
    )
    verdict = write_reports(runner, sha)
    print((out / "report.md").read_text(encoding="utf-8"), end="")
    return 0 if verdict == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
