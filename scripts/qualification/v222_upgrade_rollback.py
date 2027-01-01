#!/usr/bin/env python3
"""Upgrade a disposable v2.2.2 install and verify the candidate after restart.

Installs the published v2.2.2 release with its own installer, creates throwaway
data through the running product, upgrades it the way `decepticon update` does
(launcher, Compose file, LiteLLM config and version marker), and restarts the candidate.
Every model reply comes from a stub in this process, so no provider is called
and no engagement runs against a target.

See docs/verification/v222-upgrade-rollback-proof.md for prerequisites.
"""

from __future__ import annotations

import argparse
import fcntl
import hashlib
import ipaddress
import itertools
import json
import os
import pty
import re
import secrets
import select
import shutil
import socket
import stat
import struct
import subprocess
import sys
import termios
import threading
import time
import urllib.error
import urllib.request
import uuid
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SNAPSHOT_HELPER = Path(__file__).resolve().parent / "v222_rollback_snapshot.sh"
OLD_TAG = "v2.2.2"
REQUIRED_CANDIDATE_IMAGES = ("quantum-agent", "litellm", "skillogy", "sandbox", "openshell-gateway")
SOURCE_FILES = (
    ".langgraph_checkpoint.1.pckl",
    ".langgraph_checkpoint.2.pckl",
    ".langgraph_checkpoint.3.pckl",
    ".langgraph_ops.pckl",
    ".langgraph_retry_counter.pckl",
    "store.pckl",
    "store.vectors.pckl",
)
ENGAGEMENT = "upgrade-proof"
LEGACY_ROE = {
    "engagement_name": ENGAGEMENT,
    "machine_enforcement": {
        # TEST-NET-1 can never authorize a real target in this fixture.
        "in_scope": [{"pattern": "192.0.2.10", "type": "ip"}],
        "out_of_scope": [],
        "authorized_windows": [{"start": "2026-01-01T00:00:00Z", "end": "2027-12-31T00:00:00Z"}],
    },
}
QUESTION = "upgrade proof: saved question"
ANSWER = "upgrade proof: saved answer"
CANDIDATE_QUESTION = "upgrade proof: candidate question"
ROLLBACK_QUESTION = "upgrade proof: rollback question"
UPGRADED_FILES = ("docker-compose.yml", "config/litellm.yaml", ".version")
ANSI = re.compile(rb"\x1b(\[[0-9;?<>=]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|[@-_])")
# Active lines in the v2.2.2 .env template that the candidate comments out.
STOCK_PLACEHOLDERS = {
    "LMSTUDIO_API_BASE": "http://host.docker.internal:1234/v1",
    "LMSTUDIO_MODEL": "your-lmstudio-model-here",
    "LMSTUDIO_API_KEY": "lm-studio",
}
# Keys the launcher may add to an existing .env. Anything else that changes is a failure.
PORT_KEYS = (
    "LITELLM_PORT",
    "POSTGRES_PORT",
    "NEO4J_HTTP_PORT",
    "NEO4J_BOLT_PORT",
    "LANGGRAPH_PORT",
)
RESTORE_PORT_KEYS = (*PORT_KEYS, "WEB_PORT", "TERMINAL_PORT", "SKILLOGY_REST_PORT", "BHCE_PORT")


class Stub(BaseHTTPRequestHandler):
    """OpenAI-compatible chat endpoint that always answers with ANSWER."""

    def log_message(self, *args: object) -> None:
        return

    def do_GET(self) -> None:
        self._json({"object": "list", "data": [{"id": "proof-model", "object": "model"}]})

    def do_POST(self) -> None:
        body = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        base = {"id": "chatcmpl-proof", "created": 0, "model": body.get("model", "proof-model")}
        usage = {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        if not body.get("stream"):
            message = {"role": "assistant", "content": ANSWER}
            choice = {"index": 0, "message": message, "finish_reason": "stop"}
            self._json({**base, "object": "chat.completion", "choices": [choice], "usage": usage})
            return
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for delta, finish in (({"role": "assistant", "content": ANSWER}, None), ({}, "stop")):
            chunk = {
                **base,
                "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
        self.wfile.write(b"data: [DONE]\n\n")

    def _json(self, value: object) -> None:
        payload = json.dumps(value).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def listed_assistant(rows: object) -> str | None:
    if not isinstance(rows, list) or not all(isinstance(row, dict) for row in rows):
        return None
    for row in rows:
        key = row.get("assistant_id")
        if row.get("graph_id") == "decepticon" and isinstance(key, str) and key.strip():
            return key
    return None


def exact_chat_reply(result: object, question: str) -> bool:
    """Check the wait response independently of the later checkpoint readback."""
    if not isinstance(result, dict) or any(
        result.get(key) for key in ("error", "__error__", "__interrupt__")
    ):
        return False
    messages = result.get("messages")
    return (
        isinstance(messages, list)
        and len(messages) == 2
        and all(isinstance(row, dict) for row in messages)
        and [(row.get("type"), row.get("content")) for row in messages]
        == [("human", question), ("ai", ANSWER)]
    )


def assistant_inventory(seed: object, candidate: object) -> dict[str, object]:
    """Compare public API rows before any candidate chat. Return counts only."""

    def index(rows: object) -> dict[str, dict] | None:
        if not isinstance(rows, list) or not 0 < len(rows) < 100:
            return None
        result = {}
        for row in rows:
            if not isinstance(row, dict):
                return None
            key = row.get("assistant_id")
            if (
                not isinstance(key, str)
                or not key
                or key in result
                or type(row.get("version")) is not int
            ):
                return None
            result[key] = row
        return result

    old, new = index(seed), index(candidate)
    if old is None or new is None:
        return {"available": False}
    common = old.keys() & new.keys()
    advanced = {k for k in common if new[k]["version"] > old[k]["version"]}
    descriptions = {k for k in common if new[k].get("description") != old[k].get("description")}
    return {
        "available": True,
        "matched": len(common),
        "missing": len(old) - len(common),
        "additional": len(new) - len(common),
        "advanced": len(advanced),
        "description_changed": len(descriptions),
        "both": len(advanced & descriptions),
    }


def session_metadata(question: str) -> dict[str, str]:
    # The TUI uses these fields for list filtering, display and session isolation.
    return {
        "assistantId": "decepticon",
        "title": question[:100],
        "lastUsed": "2026-01-01T00:00:00.000Z",
        "engagement_name": ENGAGEMENT,
        "workspace_path": "/workspace",
    }


def chat_input(question: str = QUESTION) -> dict[str, object]:
    """The first turn as the CLI sends it: a message bound to the engagement."""
    return {
        "messages": [{"role": "user", "content": question}],
        "engagement_name": ENGAGEMENT,
        "workspace_path": "/workspace",
    }


def lost_env_keys(before: dict[str, str], after: dict[str, str]) -> list[str]:
    """Keys whose value changed, ignoring stock placeholders the launcher comments out."""
    return sorted(
        key
        for key, value in before.items()
        if after.get(key) != value
        and not (key not in after and STOCK_PLACEHOLDERS.get(key) == value)
    )


def read_env(path: Path) -> dict[str, str]:
    pairs = (
        line.split("=", 1)
        for line in path.read_text().splitlines()
        if line and not line.startswith("#") and "=" in line
    )
    return {key: value for key, value in pairs}


def tree_contents(root: Path) -> dict[str, bytes]:
    return {
        str(path.relative_to(root)): path.read_bytes()
        for path in sorted(root.rglob("*"))
        if path.is_file()
    }


def lost_files(before: dict[str, bytes], root: Path) -> list[str]:
    """Earlier files that are gone or rewritten. Event logs may only grow."""
    after = tree_contents(root)
    return sorted(
        name
        for name, content in before.items()
        if name not in after
        or after[name] != content
        and not (name.endswith(".jsonl") and after[name].startswith(content))
    )


def command_names(help_text: str) -> set[str]:
    listing = help_text.partition("Available Commands:")[2].partition("Flags:")[0]
    return {line.split()[0] for line in listing.splitlines() if line.strip()}


def write_restore_failure_docker(wrapper: Path, real_docker: str, blocked_volume: str) -> None:
    """Delegate all Docker commands except one disposable restore volume."""
    if not re.fullmatch(r"dcrollback[0-9a-f]{16}i_postgres_data", blocked_volume):
        raise ValueError("expected a disposable restore volume")
    wrapper.write_text(
        "#!/usr/bin/env python3\n"
        "import os, sys\n"
        f"if sys.argv[1:3] == ['volume', 'create'] and sys.argv[-1] == {blocked_volume!r}:\n"
        "    print('simulated second-volume restore interruption', file=sys.stderr)\n"
        "    sys.exit(42)\n"
        f"os.execv({real_docker!r}, [{real_docker!r}, *sys.argv[1:]])\n"
    )
    wrapper.chmod(0o700)


class Install:
    commands = itertools.count(1)

    def __init__(self, root: Path, log_dir: Path) -> None:
        self.root = root
        self.user = root / "user"
        self.home = self.user / ".decepticon"
        self.launcher = self.user / ".local/bin/decepticon"
        self.log_dir = log_dir

    @property
    def env(self) -> dict[str, str]:
        return read_env(self.home / ".env")

    def process_env(self) -> dict[str, str]:
        keep = ("PATH", "DOCKER_HOST", "HTTPS_PROXY", "https_proxy", "SSL_CERT_FILE")
        env = {key: os.environ[key] for key in keep if key in os.environ}
        env.update(HOME=str(self.user), DECEPTICON_HOME=str(self.home), TERM="xterm")
        if (self.home / ".env").exists():
            for key in ("DECEPTICON_COMPOSE_PROJECT", "DECEPTICON_STACK_NAME"):
                env[key] = self.env[key]
        return env

    def log(self, label: str, output: str) -> None:
        (self.log_dir / f"{next(self.commands):02d}-{label}.log").write_text(output)

    def run(
        self,
        label: str,
        args: list[str],
        timeout: int = 900,
        env_overrides: dict[str, str] | None = None,
    ) -> tuple[int, str]:
        env = self.process_env()
        if env_overrides:
            env.update(env_overrides)
        done = subprocess.run(
            args,
            env=env,
            cwd=self.root,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=timeout,
            check=False,
        )
        self.log(label, done.stdout)
        return done.returncode, done.stdout

    def answer_prompt(
        self,
        label: str,
        args: list[str],
        key: bytes,
        timeout: int = 600,
        marker: bytes = b"Yes, migrate",
    ) -> tuple[int, str]:
        """Run `migrate` on a terminal and answer its consent prompt with y or n."""
        pid, fd = pty.fork()
        if pid == 0:
            # A pty starts at 0x0, where the prompt draws nothing.
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
            os.chdir(self.root)
            os.execve(args[0], args, self.process_env())
        output = bytearray()
        answered = False
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if not select.select([fd], [], [], 1)[0]:
                continue
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                break
            if not chunk:
                break
            output += chunk
            # The launcher queries the terminal before drawing its prompt.
            if b"\x1b[6n" in chunk:
                os.write(fd, b"\x1b[1;1R")
            screen = ANSI.sub(b"", bytes(output))
            if not answered and marker in screen:
                time.sleep(1)
                os.write(fd, key)
                answered = True
        else:
            os.kill(pid, 9)
            output += b"\n[harness] timed out waiting for the command\n"
        status = os.waitpid(pid, 0)[1]
        text = ANSI.sub(b"", bytes(output)).decode(errors="replace")
        self.log(label, text)
        return os.waitstatus_to_exitcode(status), text

    def request(
        self, method: str, path: str, body: object = None, token: str | None = None
    ) -> tuple[int, object]:
        request = urllib.request.Request(
            f"http://127.0.0.1:{self.env['LANGGRAPH_PORT']}{path}",
            data=None if body is None else json.dumps(body).encode(),
            method=method,
            headers={"content-type": "application/json"},
        )
        if token:
            request.add_header("authorization", f"Bearer {token}")
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        try:
            with opener.open(request, timeout=180) as response:
                status, raw = response.status, response.read()
        except urllib.error.HTTPError as error:
            status, raw = error.code, error.read()
        except (urllib.error.URLError, OSError) as error:
            return 0, str(error)
        try:
            return status, json.loads(raw) if raw else None
        except json.JSONDecodeError:
            return status, raw.decode(errors="replace")

    def serve(self, label: str) -> tuple[int, str]:
        return self.run(
            label,
            [str(self.launcher), "serve", "--engagement", ENGAGEMENT, "--no-update"],
        )

    def stop(self, label: str) -> int:
        code, _ = self.run(label, [str(self.launcher), "stop"])
        return code


class Proof:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        suffix = secrets.token_hex(8)
        self.prepared: dict[str, Install] = {}
        self.project = f"dcrollback{suffix}"
        self.report_dir = Path(args.report_dir).resolve()
        self.report_dir.mkdir(parents=True, exist_ok=True)
        self.install = Install(Path(f"/tmp/decepticon-rollback-{suffix}"), self.report_dir)
        self.checks: list[dict[str, object]] = []
        self.diagnostics: list[dict[str, object]] = []
        self.candidate_thread = ""
        self.candidate_conversation: dict[str, object] = {}
        self.candidate_state: dict[str, object] = {}
        self.candidate_target_fingerprint: dict[str, object] = {}
        self.rollback_thread = ""
        self.rollback_conversation: dict[str, object] = {}
        self.candidate_image_ids: dict[str, str] = {}
        self.stub_host = ""
        self.source_sha256: dict[str, dict[str, str]] = {}
        self.run_catalog_summary: dict[str, object] = {}

    def check(self, phase: str, name: str, passed: bool, detail: object = "") -> bool:
        if type(passed) is not bool:
            passed, detail = False, "invalid check result, expected a boolean"
        self.checks.append({"phase": phase, "name": name, "passed": passed, "detail": detail})
        print(f"{'PASS' if passed else 'FAIL'} [{phase}] {name} {detail if not passed else ''}")
        sys.stdout.flush()
        return passed

    def block(self, phase: str, name: str, reason: str) -> None:
        # Preserve the boolean contract for older readers of report.json.
        self.checks.append(
            {"phase": phase, "name": name, "passed": False, "blocked": True, "detail": reason}
        )
        print(f"BLOCKED [{phase}] {name} {reason}", flush=True)

    def outcome(self) -> tuple[str, int]:
        if not self.checks or any(
            c.get("passed") is not True
            and not (c.get("passed") is False and c.get("blocked") is True)
            for c in self.checks
        ):
            return "failed", 1
        if any(c.get("blocked") is True for c in self.checks):
            return "blocked", 2
        return "passed", 0

    def require(self, phase: str, name: str, passed: bool, detail: object = "") -> None:
        if not self.check(phase, name, passed, detail):
            raise RuntimeError(f"cannot continue after: {name}")

    def diagnostic(self, phase: str, name: str, result: dict[str, object]) -> None:
        """Record bounded probe results without raw state or source identifiers."""
        self.diagnostics.append({"phase": phase, "name": name, **result})
        print(f"PROBE [{phase}] {name} {json.dumps(result, sort_keys=True)}")
        sys.stdout.flush()

    def inspect_candidate_images(self) -> dict[str, str]:
        images = {}
        for name in REQUIRED_CANDIDATE_IMAGES:
            ref = f"ghcr.io/bittersecurity/decepticon-{name}:{self.args.tag}"
            done = subprocess.run(
                ["docker", "image", "inspect", "--format", "{{.Id}}", ref],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                check=False,
            )
            image_id = done.stdout.strip()
            self.require(
                "preflight",
                f"candidate image {ref} is present locally",
                done.returncode == 0 and bool(re.fullmatch(r"sha256:[0-9a-f]{64}", image_id)),
                {"exit": done.returncode, "expected": "local candidate image with a SHA-256 ID"},
            )
            images[ref] = image_id
        return images

    def source_hashes(self, project: str, phase: str) -> dict[str, str]:
        """Hash exactly the stopped v2 source files through a read-only volume mount."""
        volume = f"{project}_langgraph_data"
        inspected = subprocess.run(
            ["docker", "volume", "inspect", "--format", "{{json .Labels}}", volume],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )
        try:
            labels = json.loads(inspected.stdout) if inspected.returncode == 0 else {}
        except json.JSONDecodeError:
            labels = {}
        if not isinstance(labels, dict):
            labels = {}
        self.require(
            phase,
            "v2 source volume belongs to this disposable project",
            labels.get("com.docker.compose.project") == project
            and labels.get("com.docker.compose.volume") == "langgraph_data",
            inspected.stderr[-300:] if inspected.returncode else volume,
        )
        done = subprocess.run(
            [
                "docker",
                "run",
                "--rm",
                "--pull=never",
                "--network",
                "none",
                "--mount",
                f"type=volume,src={volume},dst=/source,readonly",
                "alpine:3.20",
                "sha256sum",
                *(f"/source/{name}" for name in SOURCE_FILES),
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )
        hashes = {}
        for line in done.stdout.splitlines():
            match = re.fullmatch(r"([0-9a-f]{64})  /source/(.+)", line)
            if match:
                hashes[match.group(2)] = match.group(1)
        self.require(
            phase,
            "seven v2 source files hash through a read-only mount",
            done.returncode == 0 and set(hashes) == set(SOURCE_FILES),
            done.stderr[-400:] if done.returncode else sorted(hashes),
        )
        return hashes

    def target_thread_fingerprint(
        self, install: Install, phase: str, *, thread: str | None = None
    ) -> dict[str, object]:
        """Hash one thread's persisted rows inside the candidate PostgreSQL server."""
        thread_id = str(uuid.UUID(self.candidate_thread if thread is None else thread))
        tables = {
            "thread": ("lgs_thread", "thread_id"),
            "checkpoints": ("checkpoints", "checkpoint_ns, checkpoint_id"),
            "blobs": ("checkpoint_blobs", "checkpoint_ns, channel, version"),
            "writes": ("checkpoint_writes", "checkpoint_ns, checkpoint_id, task_id, idx"),
        }
        sections = []
        for name, (table, order) in tables.items():
            sections.append(
                f"'{name}', (SELECT json_build_object('rows', count(*), "
                "'sha256', encode(sha256(convert_to(coalesce("
                f"string_agg(to_jsonb(t)::text, chr(10) ORDER BY {order}), ''), "
                "'UTF8')), 'hex')) "
                f"FROM {table} AS t WHERE thread_id = '{thread_id}')"
            )
        sql = "SELECT json_build_object(" + ", ".join(sections) + ")"
        project = install.env["DECEPTICON_COMPOSE_PROJECT"]
        done = subprocess.run(
            [
                "docker",
                "compose",
                "--project-name",
                project,
                "--env-file",
                str(install.home / ".env"),
                "-f",
                str(install.home / "docker-compose.yml"),
                "exec",
                "-T",
                "postgres",
                "sh",
                "-c",
                'PGPASSWORD="$POSTGRES_PASSWORD" exec psql -U "$POSTGRES_USER" '
                '-d decepticon_quantum -X -q -A -t -v ON_ERROR_STOP=1 -c "$1"',
                "fingerprint",
                sql,
            ],
            env=install.process_env(),
            cwd=install.root,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=45,
            check=False,
        )
        output = done.stdout
        try:
            result = json.loads(output.strip().splitlines()[-1]) if done.returncode == 0 else {}
        except (ValueError, IndexError):
            result = {}
        valid = isinstance(result, dict) and set(result) == set(tables)
        if valid:
            valid = all(
                isinstance(row, dict)
                and type(row.get("rows")) is int
                and isinstance(row.get("sha256"), str)
                and re.fullmatch(r"[0-9a-f]{64}", row["sha256"])
                for row in result.values()
            )
        self.check(
            phase,
            "candidate PostgreSQL rows fingerprint through the installed stack",
            bool(valid),
            f"fingerprint unavailable (exit {done.returncode})" if not valid else "",
        )
        return result if valid else {}

    def catalog_source_runs(self, phase: str, expected_hashes: dict[str, str]) -> None:
        """Record only aggregate v2 run state, never source IDs or payloads."""
        image = f"ghcr.io/bittersecurity/decepticon-quantum-agent:{self.args.tag}"
        volume = f"{self.project}_langgraph_data"
        done = subprocess.run(
            [
                "docker",
                "run",
                "--rm",
                "--pull=never",
                "--network",
                "none",
                "--user",
                "0:0",
                "--mount",
                f"type=volume,src={volume},dst=/source,readonly",
                "--entrypoint",
                "python_checkpoint_migrate",
                image,
                "run-catalog",
                "/source",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )
        try:
            catalog = json.loads(done.stdout) if done.returncode == 0 else None
        except json.JSONDecodeError:
            catalog = None
        shapes = catalog.get("non_json_shapes", []) if isinstance(catalog, dict) else None
        valid = (
            isinstance(catalog, dict)
            and catalog.get("format") == "decepticon-v2.2.2-run-inventory-v1"
            and isinstance(catalog.get("source_files"), list)
            and isinstance(catalog.get("run_rows"), list)
            and isinstance(catalog.get("counter_rows"), list)
            and isinstance(shapes, list)
            and all(isinstance(shape, str) for shape in shapes)
        )
        if not self.check(
            phase,
            "candidate helper catalogs stopped v2 run and retry state",
            valid,
            f"helper exit {done.returncode}" if not valid else "",
        ):
            return
        source_files = catalog["source_files"]
        source_hashes = {
            row["name"]: row["sha256"]
            for row in source_files
            if isinstance(row, dict)
            and isinstance(row.get("name"), str)
            and isinstance(row.get("sha256"), str)
        }
        if not self.check(
            phase,
            "run catalog matches the independently hashed source files",
            source_hashes == expected_hashes and len(source_files) == len(SOURCE_FILES),
        ):
            return
        runs = catalog["run_rows"]
        counters = catalog["counter_rows"]
        if not self.check(
            phase,
            "run catalog rows have the expected summary shape",
            all(isinstance(row, dict) and isinstance(row.get("status"), str) for row in runs)
            and all(
                isinstance(row, dict) and isinstance(row.get("present_in_runs"), bool)
                for row in counters
            ),
        ):
            return
        statuses = Counter(row["status"] for row in runs)
        summary = {
            "run_count": len(runs),
            "retry_counter_count": len(counters),
            "orphan_retry_counter_count": sum(not row["present_in_runs"] for row in counters),
            "run_status_counts": dict(sorted(statuses.items())),
            "non_json_shapes": shapes,
        }
        if phase != "seed":
            self.diagnostic(
                phase,
                "post-rollback run inventory",
                {
                    key: summary[key]
                    for key in ("run_count", "retry_counter_count", "orphan_retry_counter_count")
                },
            )
            return
        self.run_catalog_summary = summary
        self.check(phase, "v2 run and retry counts recorded without IDs", True, summary)
        print(f"v2 run catalog summary: {json.dumps(summary, sort_keys=True)}")
        sys.stdout.flush()
        self.check(
            phase,
            "ordinary v2 chat leaves one successful run and its retry counter",
            len(runs) == 1
            and statuses == {"success": 1}
            and len(counters) == 1
            and counters[0]["present_in_runs"],
            summary,
        )

    def probe_source_preflight(self, phase: str = "seed") -> None:
        """Use the selected helper on the stopped source without touching a target."""
        image = f"ghcr.io/bittersecurity/decepticon-quantum-agent:{self.args.tag}"
        volume = f"{self.project}_langgraph_data"
        done = subprocess.run(
            [
                "docker",
                "run",
                "--rm",
                "--pull=never",
                "--network",
                "none",
                "--user",
                "0:0",
                "--mount",
                f"type=volume,src={volume},dst=/source,readonly",
                "--entrypoint",
                "python_checkpoint_migrate",
                image,
                "preflight",
                "/source",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )
        self.check(
            phase,
            "selected helper preflights the stopped v2 chat",
            done.returncode == 0,
            self.planner_failure(done.stderr.encode(), done.returncode) if done.returncode else "",
        )

    @staticmethod
    def planner_failure(stderr: bytes, code: int) -> str:
        """Classify helper refusal without exposing source paths or payloads."""
        prefix = b"python_checkpoint_migrate: "
        if stderr.startswith(prefix):
            for marker in (
                "unsupported thread(s)",
                "terminal run",
                "retry counter",
                "unmapped data",
                "unsupported pickle",
                "checkpoint",
                "assistant",
                "cron",
                "SOURCE is live",
                "target schema",
                "migration intent",
                "migration receipt",
                "decode failed",
            ):
                if marker.encode() in stderr[len(prefix) :]:
                    return f"helper refused: {marker}"
            return "helper refused: unclassified"
        return f"helper exit {code}"

    def start_stub(self) -> ThreadingHTTPServer:
        host = self.args.stub_host
        if not host:
            # A UDP connect chooses the host's outbound interface without
            # sending a packet. Rootless Docker need not expose its bridge
            # gateway as a bindable address on the host.
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
                route.connect(("192.0.2.1", 9))
                host = route.getsockname()[0]
        try:
            address = ipaddress.IPv4Address(host)
        except ipaddress.AddressValueError:
            self.check("preflight", "stub host is a valid IPv4 address", False, host)
            raise RuntimeError("cannot continue after: invalid stub host") from None
        self.require(
            "preflight",
            "stub binds a non-loopback host IPv4 address",
            not (address.is_loopback or address.is_multicast or address.is_unspecified),
            host,
        )
        stub = ThreadingHTTPServer((host, self.args.stub_port), Stub)
        threading.Thread(target=stub.serve_forever, daemon=True).start()
        self.stub_host = host
        try:
            probe = subprocess.run(
                [
                    "docker",
                    "run",
                    "--rm",
                    "--pull=never",
                    "--network",
                    "bridge",
                    *[
                        part
                        for key in (
                            "HTTP_PROXY",
                            "HTTPS_PROXY",
                            "ALL_PROXY",
                            "http_proxy",
                            "https_proxy",
                            "all_proxy",
                        )
                        for part in ("--env", f"{key}=")
                    ],
                    "alpine:3.20",
                    "wget",
                    "-Y",
                    "off",
                    "-qO-",
                    "--timeout=5",
                    f"http://{host}:{self.args.stub_port}/v1/models",
                ],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=30,
                check=False,
            )
            self.require(
                "preflight",
                "a disposable Docker container reaches the model stub",
                probe.returncode == 0 and "proof-model" in probe.stdout,
                probe.stderr[-400:] if probe.returncode else probe.stdout[-300:],
            )
        except (RuntimeError, OSError, subprocess.SubprocessError):
            stub.shutdown()
            raise
        return stub

    # v2.2.2

    def install_old(self) -> None:
        install = self.install
        install.user.mkdir(parents=True)
        script = install.root / "install.sh"
        script.write_bytes(
            subprocess.check_output(
                ["git", "-C", str(REPO), "show", f"{OLD_TAG}:scripts/install.sh"]
            )
        )
        done = subprocess.run(
            ["bash", str(script)],
            env={**install.process_env(), "VERSION": "2.2.2", "SKIP_PULL": "true"},
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            check=False,
        )
        install.log("install", done.stdout)
        self.require("install", "published v2.2.2 installer succeeds", done.returncode == 0)

        base = self.args.port_base
        settings = {
            "DECEPTICON_HOME": str(install.home),
            "DECEPTICON_VERSION": "2.2.2",
            "DECEPTICON_COMPOSE_PROJECT": self.project,
            "DECEPTICON_STACK_NAME": self.project,
            **{key: str(base + offset) for offset, key in enumerate(PORT_KEYS)},
            "CUSTOM_OPENAI_API_BASE": f"http://{self.stub_host}:{self.args.stub_port}/v1",
            "CUSTOM_OPENAI_API_KEY": f"sk-proof-{secrets.token_hex(16)}",
            "CUSTOM_OPENAI_MODEL": "proof-model",
            "DECEPTICON_LITELLM_MODELS": "custom/proof-model",
            "DECEPTICON_AUTH_PRIORITY": "custom_openai_api",
            "DECEPTICON_TELEMETRY": "off",
            "AUTO_UPDATE": "false",
            "LITELLM_MASTER_KEY": f"sk-{secrets.token_hex(16)}",
            "LITELLM_SALT_KEY": f"sk-{secrets.token_hex(16)}",
            "POSTGRES_PASSWORD": secrets.token_hex(16),
            "NEO4J_PASSWORD": secrets.token_hex(16),
            "BHCE_POSTGRES_PASSWORD": secrets.token_hex(16),
            "BHCE_DEFAULT_ADMIN_PASSWORD": f"Aa1!{secrets.token_hex(12)}",
            "UPGRADE_PROOF_OPERATOR_VALUE": "keep-me",
        }
        lines = [
            line
            for line in (install.home / ".env.example").read_text().splitlines()
            if line.split("=", 1)[0] not in settings
        ]
        lines += [f"{key}={value}" for key, value in settings.items()]
        env_path = install.home / ".env"
        env_path.write_text("\n".join(lines) + "\n")
        env_path.chmod(0o600)

        plan = install.home / "workspace" / ENGAGEMENT / "plan"
        plan.mkdir(parents=True)
        if self.args.workspace == "legacy":
            # TEST-NET-1: a scope that cannot name a real host.
            (plan / "roe.json").write_text(json.dumps(LEGACY_ROE, indent=2) + "\n")
        (plan.parent / "operator-note.md").write_text("upgrade proof workspace note\n")

    def session_list(self, token: str | None, install: Install | None = None) -> tuple[int, object]:
        """Use the same engagement filter for imported and fresh sessions."""
        return (install or self.install).request(
            "POST",
            "/threads/search",
            {
                "metadata": {"engagement_name": ENGAGEMENT},
                "sort_by": "updated_at",
                "sort_order": "desc",
                "limit": 100,
                "offset": 0,
            },
            token=token,
        )

    def check_session(
        self,
        phase: str,
        thread: str,
        question: str,
        token: str | None = None,
        install: Install | None = None,
    ) -> None:
        """Validate both the TUI picker and direct resume, without logging session data."""
        selected = install or self.install
        expected = session_metadata(question)
        status, row = selected.request("GET", f"/threads/{thread}", token=token)
        search_status, rows = self.session_list(token, selected)
        matches = (
            [r for r in rows if isinstance(r, dict) and r.get("thread_id") == thread]
            if isinstance(rows, list)
            else []
        )

        def differences(item: object) -> list[str]:
            metadata = item.get("metadata") if isinstance(item, dict) else None
            if not isinstance(metadata, dict) or item.get("thread_id") != thread:
                return ["thread_id or metadata"]
            return [key for key, value in expected.items() if metadata.get(key) != value]

        direct = differences(row)
        listed = differences(matches[0]) if len(matches) == 1 else ["unique session"]
        self.require(
            phase,
            ("original" if question == QUESTION else "new")
            + " session retains TUI metadata in lookup and search",
            status == 200 and search_status == 200 and not direct and not listed,
            {
                "lookup_status": status,
                "search_status": search_status,
                "lookup_mismatches": direct,
                "search_mismatches": listed,
                "next": "check the session metadata and engagement filter before resuming",
            },
        )

    def seed(self) -> dict[str, object]:
        install = self.install
        code, _ = install.serve("old-serve")
        self.require("seed", "v2.2.2 `serve` starts the stack", code == 0)
        status, assistants = install.request("POST", "/assistants/search", {"limit": 100})
        assistant_id = listed_assistant(assistants)
        self.require(
            "seed",
            "v2.2.2 lists a Decepticon assistant with an ID",
            status == 200 and assistant_id is not None,
            status,
        )

        def new_thread() -> str:
            body = (
                {}
                if self.args.dataset == "conversation"
                else {"metadata": {"graph_id": "decepticon"}}
            )
            status, thread = install.request("POST", "/threads", body)
            self.require("seed", "v2.2.2 creates a thread", status == 200, status)
            return thread["thread_id"]

        if self.args.dataset == "conversation":
            thread = new_thread()
            # v2.2.2 creates an empty thread and saves picker metadata separately.
            status, _ = install.request(
                "PATCH", f"/threads/{thread}", {"metadata": session_metadata(QUESTION)}
            )
            self.require("seed", "v2.2.2 saves TUI session metadata", status == 200, status)
            status, result = install.request(
                "POST",
                f"/threads/{thread}/runs/wait",
                {
                    "assistant_id": assistant_id,
                    "input": chat_input(),
                },
            )
            self.require(
                "seed",
                "v2.2.2 completes a chat run",
                status == 200 and exact_chat_reply(result, QUESTION),
                {"status": status, "expected": "one human question followed by the exact AI reply"},
            )
        else:
            thread = new_thread()
            status, result = install.request(
                "POST",
                f"/threads/{thread}/state",
                {
                    "values": {
                        "messages": [
                            {"type": "human", "content": QUESTION},
                            {"type": "ai", "content": ANSWER},
                        ]
                    },
                    "as_node": "SearchRuntimeMiddleware.after_model",
                },
            )
            self.require("seed", "v2.2.2 saves thread state", status == 200, str(result)[:600])
        if self.args.dataset == "conversation":
            self.check_session("seed", thread, QUESTION)
        saved = self.conversation(install, thread)
        self.require(
            "seed",
            "published install reads back the exact seeded conversation",
            saved.get("status") == 200
            and saved.get("messages") == [["human", QUESTION], ["ai", ANSWER]],
            saved.get("status"),
        )
        return {
            "threads": {thread: saved},
            "seed_assistants": assistants,
            "workspace": tree_contents(install.home / "workspace"),
            "env": install.env,
        }

    def conversation(
        self, install: Install, thread: str, token: str | None = None
    ) -> dict[str, object]:
        status, state = install.request("GET", f"/threads/{thread}/state", token=token)
        if status != 200 or not isinstance(state, dict):
            return {"status": status, "error": str(state)[:300]}
        values = state.get("values") or {}
        messages = values.get("messages", []) if isinstance(values, dict) else None
        if not isinstance(messages, list) or not all(isinstance(m, dict) for m in messages):
            return {"status": status, "error": "invalid conversation messages"}
        return {
            "status": 200,
            "checkpoint_id": (state.get("checkpoint") or {}).get("checkpoint_id")
            or state.get("checkpoint_id"),
            "messages": [[m.get("type"), m.get("content")] for m in messages],
        }

    def snapshot(self) -> None:
        code, output = self.install.run(
            "snapshot",
            [
                "bash",
                str(SNAPSHOT_HELPER),
                "snapshot",
                str(self.install.root),
                self.project,
                str(self.install.root / "backups/pre-upgrade"),
            ],
        )
        self.require("backup", "stopped install is archived", code == 0, output[-600:])

    def rollback_after_interrupted_upgrade(self, before: dict[str, object]) -> None:
        """Reopen the pre-upgrade snapshot with the published v2 launcher.

        The candidate may have created its own target database. Keep that
        generation in the original disposable project; restore the historical
        installation to a different root and Compose project.
        """
        phase = "failed-upgrade-rollback"
        original = self.install
        restored_project = self.project + "b"
        restored = Install(original.root.with_name(original.root.name + "b"), self.report_dir)
        self.require(
            phase,
            "restore uses a fresh disposable root and project",
            restored.root.parent == Path("/tmp")
            and restored.root.name.startswith("decepticon-rollback-")
            and not os.path.lexists(restored.root)
            and not any(self.project_resources(restored_project).values()),
        )
        self.prepared[restored_project] = restored

        self.require(
            phase, "candidate services stop before rollback", original.stop("rollback-stop") == 0
        )
        self.source_sha256["after-interruption"] = self.source_hashes(self.project, phase)
        self.check(
            phase,
            "original v2 source remains byte-identical after interruption",
            self.source_sha256["after-interruption"] == self.source_sha256["before"],
        )
        backup = original.root / "backups/pre-upgrade"
        if self.args.interrupt_restore is True:
            self.interrupt_restore_once(backup)
        code, output = original.run(
            "rollback-restore",
            [
                "bash",
                str(SNAPSHOT_HELPER),
                "restore",
                str(backup),
                str(restored.root),
                restored_project,
                str(self.args.port_base + 100),
            ],
        )
        self.require(
            phase, "verified v2 snapshot restores to a new project", code == 0, output[-600:]
        )
        old_binary = self.report_dir / "old-files/decepticon"
        self.require(
            phase,
            "restored launcher matches the pre-upgrade v2 executable",
            hashlib.sha256(restored.launcher.read_bytes()).digest()
            == hashlib.sha256(old_binary.read_bytes()).digest(),
        )
        self.source_sha256["restored"] = self.source_hashes(restored_project, phase)
        self.require(
            phase,
            "restored v2 source files match the pre-upgrade archive",
            self.source_sha256["restored"] == self.source_sha256["before"],
        )
        allowed_changes = {
            "DECEPTICON_HOME",
            "DECEPTICON_COMPOSE_PROJECT",
            "DECEPTICON_STACK_NAME",
            *RESTORE_PORT_KEYS,
        }
        changed = [
            key
            for key, value in before["env"].items()
            if key not in allowed_changes and restored.env.get(key) != value
        ]
        self.require(phase, "restored v2 operator settings match", not changed, changed)
        self.require(
            phase,
            "restored v2 workspace files match",
            tree_contents(restored.home / "workspace") == before["workspace"],
        )

        code, output = restored.serve("rollback-old-serve")
        self.require(
            phase, "published v2.2.2 launcher starts the restored stack", code == 0, output[-600:]
        )
        for thread, saved in before["threads"].items():
            if self.args.dataset == "conversation":
                self.check_session(phase, thread, QUESTION, install=restored)
            self.require(
                phase,
                "published v2.2.2 API reads the original checkpoint and messages",
                self.conversation(restored, thread) == saved,
            )
        self.require(phase, "restored v2 stack stops", restored.stop("rollback-old-stop") == 0)
        code, output = restored.serve("rollback-old-restart")
        self.require(
            phase, "published v2.2.2 launcher restarts the restored stack", code == 0, output[-600:]
        )
        for thread, saved in before["threads"].items():
            if self.args.dataset == "conversation":
                self.check_session(phase, thread, QUESTION, install=restored)
            self.require(
                phase,
                "v2 checkpoint and messages survive restored restart",
                self.conversation(restored, thread) == saved,
            )

    def interrupt_restore_once(self, backup: Path) -> None:
        """Fail only the second volume creation in a disposable restore."""
        phase = "interrupted-restore"
        original = self.install
        failed_project = self.project + "i"
        failed = Install(original.root.with_name(original.root.name + "i"), self.report_dir)
        self.require(
            phase,
            "failure injection uses a fresh disposable root and project",
            failed.root.parent == Path("/tmp")
            and failed.root.name.startswith("decepticon-rollback-")
            and not os.path.lexists(failed.root)
            and not any(self.project_resources(failed_project).values()),
        )
        self.prepared[failed_project] = failed
        real_docker = shutil.which("docker")
        self.require(phase, "Docker executable is available", bool(real_docker))
        wrapper_dir = original.root / "restore-failure-bin"
        wrapper_dir.mkdir(mode=0o700)
        wrapper = wrapper_dir / "docker"
        blocked_volume = f"{failed_project}_postgres_data"
        write_restore_failure_docker(wrapper, real_docker, blocked_volume)
        code, _ = original.run(
            "injected-restore",
            [
                "bash",
                str(SNAPSHOT_HELPER),
                "restore",
                str(backup),
                str(failed.root),
                failed_project,
                str(self.args.port_base + 200),
            ],
            env_overrides={"PATH": f"{wrapper_dir}:{original.process_env()['PATH']}"},
        )
        resources = self.project_resources(failed_project)
        self.require(
            phase,
            "second volume failure leaves no published v2 home",
            code == 42
            and not (failed.root / "user").exists()
            and resources["volumes"] == [f"{failed_project}_langgraph_data"]
            and not resources["containers"]
            and not resources["networks"],
            {"exit": code, "volume_count": len(resources["volumes"])},
        )
        after = self.source_hashes(self.project, phase)
        self.require(
            phase,
            "interrupted restore preserves the original v2 source",
            after == self.source_sha256["before"],
        )

    # Candidate

    def install_candidate_files(self) -> None:
        install = self.install
        shutil.copy2(self.args.launcher, install.launcher)
        for name in UPGRADED_FILES[:-1]:
            shutil.copy2(REPO / name, install.home / name)
        (install.home / ".version").write_text(self.args.tag + "\n")

    def seed_unverified_target(self) -> None:
        """Create a disposable target DB without a migration receipt."""
        phase = "failed-upgrade"
        install = self.install
        self.require(
            phase,
            "target conflict belongs to the prepared disposable project",
            self.prepared.get(self.project) is install
            and install.root.parent == Path("/tmp")
            and install.root.name.startswith("decepticon-rollback-"),
        )
        compose = [
            "docker",
            "compose",
            "--project-name",
            self.project,
            "--env-file",
            str(install.home / ".env"),
            "-f",
            str(install.home / "docker-compose.yml"),
        ]
        code, output = install.run(
            "conflict-postgres-start",
            [*compose, "up", "-d", "--no-deps", "--wait", "--wait-timeout", "120", "postgres"],
        )
        self.require(phase, "disposable candidate Postgres starts", code == 0, output[-600:])
        code, output = install.run(
            "conflict-target-create",
            [
                *compose,
                "exec",
                "-T",
                "postgres",
                "psql",
                "-v",
                "ON_ERROR_STOP=1",
                "-U",
                "decepticon",
                "-d",
                "litellm",
                "-c",
                "CREATE DATABASE decepticon_quantum",
            ],
        )
        self.require(phase, "unverified target exists before migration", code == 0, output[-600:])

    def upgrade(self, before: dict[str, object]) -> None:
        install = self.install
        old = self.report_dir / "old-files"
        for name in UPGRADED_FILES:
            (old / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(install.home / name, old / name)
        shutil.copy2(install.launcher, old / "decepticon")
        self.install_candidate_files()
        if self.args.fail_with_existing_target is True:
            self.seed_unverified_target()

        migrate = [str(install.launcher), "migrate"]
        if self.args.start_fresh:
            code, output = install.answer_prompt("fresh-decision", migrate, b"n")
            self.require(
                "upgrade",
                "operator explicitly declined import on the first prompt",
                code == 0
                and "No, start fresh" in output
                and "Python checkpoints were not migrated. Originals stay readable." in output,
                {"exit": code},
            )
        else:
            code, output = install.answer_prompt("migrate-yes", migrate, b"y")
        self.source_sha256["after-migrate"] = self.source_hashes(self.project, "upgrade")
        if (
            self.args.interrupt_after_migrate is True
            or self.args.fail_with_existing_target is True
            or self.args.interrupt_restore is True
        ):
            expected_completion = not self.args.fail_with_existing_target
            self.check(
                "upgrade",
                "migration outcome matches the controlled upgrade boundary",
                (code == 0)
                if expected_completion
                else (code != 0 and "existing Quantum target cannot be verified" in output),
                {"exit": code},
            )
            self.check(
                "upgrade",
                "v2 source files remain byte-identical before rollback",
                self.source_sha256["after-migrate"] == self.source_sha256["before"],
            )
            self.rollback_after_interrupted_upgrade(before)
            return
        self.require(
            "upgrade",
            "v2 source files are byte-identical after the migration attempt",
            self.source_sha256["after-migrate"] == self.source_sha256["before"],
        )
        migrated = not self.args.start_fresh and self.check(
            "upgrade", "`decepticon migrate` keeps saved conversations", code == 0, output[-900:]
        )
        if not self.args.start_fresh and not migrated:
            # What an operator can still do: keep the old history where it is.
            code, output = install.answer_prompt("migrate-no", migrate, b"n")
            self.check(
                "upgrade",
                "`decepticon migrate` accepts 'No, start fresh' after the refusal",
                code == 0,
                output[-900:],
            )
        started = self.start_candidate()
        _, help_text = install.run("new-help", [str(install.launcher), "--help"])
        _, old_help = install.run("old-help", [str(old / "decepticon"), "--help"])
        removed = sorted(command_names(old_help) - command_names(help_text))
        self.check(
            "upgrade",
            "every v2.2.2 launcher command still exists",
            bool(command_names(old_help)) and not removed,
            removed,
        )
        if started:
            code, output = install.run("new-status", [str(install.launcher), "status"])
            self.check("upgrade", "`decepticon status` succeeds", code == 0, output[-600:])
        self.probe_candidate(before, started, migrated)
        if started:
            self.restart_candidate(before)

    def start_candidate(self) -> bool:
        phase = "upgrade"
        install = self.install
        legacy = self.args.workspace == "legacy"
        if legacy:
            self.require(
                phase, "no prior approval in the disposable installation", self.no_trusted_scope()
            )
        code, output = install.serve("new-serve")
        if not legacy:
            detail: dict[str, object] = {"exit": code}
            if code:
                # Only report known launcher stages. Compose output can contain secrets.
                detail["stage"] = next(
                    (
                        stage
                        for stage in (
                            "prepare OpenShell gateway",
                            "start services",
                            "service readiness",
                            "sync trusted engagement state",
                            "restore release config",
                            "container runtime unavailable",
                            "cannot verify migrated Quantum checkpoints",
                            "migrated Quantum checkpoint verification failed",
                        )
                        if stage + ":" in output
                    ),
                    "unclassified",
                )
                detail["next"] = "Inspect decepticon doctor and local service logs before retrying"
            return self.check(phase, "candidate `serve` starts after `migrate`", code == 0, detail)
        # A launcher crash, timeout or successful unattended start cannot
        # establish that the explicit scope decision was enforced.
        self.require(
            phase,
            "unattended start refuses unapproved legacy scope",
            code == 1 and "existing workspace scope needs explicit operator approval" in output,
            {"exit": code},
        )
        self.check(phase, "refusal does not create a trusted scope", self.no_trusted_scope())
        code, running = install.run(
            "refused-service-check",
            [
                "docker",
                "ps",
                "--quiet",
                "--filter",
                f"label=com.docker.compose.project={self.project}",
                "--filter",
                "label=com.docker.compose.service=langgraph",
            ],
        )
        self.check(
            phase,
            "no candidate API container running for this project after refusal",
            code == 0 and not running.strip(),
            {"exit": code},
        )
        after = self.source_hashes(self.project, phase)
        self.source_sha256["after-refusal"] = after
        self.check(
            phase,
            "refusal preserves every v2 source file",
            bool(after) and after == self.source_sha256["before"],
        )
        reviewed = self.review_disposable_legacy_scope()
        digest = hashlib.sha256(reviewed).hexdigest()
        command = [
            str(install.launcher),
            "serve",
            "--engagement",
            ENGAGEMENT,
            "--no-update",
        ]
        code, output = install.answer_prompt(
            "approved-serve", command, b"y", marker=b"Trust these bytes", timeout=900
        )
        self.require(
            phase,
            "interactive approval displays the reviewed legacy scope digest",
            digest in output and "Trust this existing workspace scope?" in output,
            {"exit": code},
        )
        self.require(
            phase,
            "candidate starts after operator review",
            code == 0,
            {"exit": code},
        )
        trusted = install.home / "trusted" / ENGAGEMENT / "roe.json"
        self.require(
            phase,
            "trusted scope equals the reviewed TEST-NET-1 fixture",
            trusted.is_file() and not trusted.is_symlink() and trusted.read_bytes() == reviewed,
        )
        after_approval = self.source_hashes(self.project, phase)
        self.check(
            phase,
            "approval preserves every v2 source file",
            bool(after_approval) and after_approval == self.source_sha256["before"],
        )
        return True

    def review_disposable_legacy_scope(self) -> bytes:
        """Approve only the exact synthetic TEST-NET-1 bytes this harness wrote.

        This check is intentionally before the launcher prompt. A copied real
        workspace or a changed RoE must fail without an automated approval.
        The launcher rechecks the SHA-256 before promoting it into trusted state.
        """
        install = self.install
        root = install.root.resolve()
        self.require(
            "upgrade",
            "scope review belongs to a disposable installation",
            root.parent == Path("/tmp") and root.name.startswith("decepticon-rollback-"),
        )
        roe = install.home / "workspace" / ENGAGEMENT / "plan" / "roe.json"
        info = roe.lstat()
        self.require(
            "upgrade",
            "legacy scope is a regular file under the disposable home",
            stat.S_ISREG(info.st_mode)
            and not roe.is_symlink()
            and roe.resolve().is_relative_to(root),
        )
        reviewed = roe.read_bytes()
        expected = (json.dumps(LEGACY_ROE, indent=2) + "\n").encode()
        self.require(
            "upgrade",
            "legacy scope matches the reviewed TEST-NET-1 fixture exactly",
            reviewed == expected,
        )
        return reviewed

    def no_trusted_scope(self) -> bool:
        directory = self.install.home / "trusted"
        for path in (directory, directory / ENGAGEMENT, directory / ENGAGEMENT / "roe.json"):
            try:
                mode = path.lstat().st_mode
            except FileNotFoundError:
                return True
            if not stat.S_ISDIR(mode):
                return False
        return False

    def check_excluded_thread(
        self, phase: str, thread: str, token: str, *, new_thread: str | None = None
    ) -> None:
        """A 404 alone cannot distinguish missing state from denied access."""
        self.require(phase, "authenticated client for the fresh installation", bool(token))
        state = self.conversation(self.install, thread, token)
        self.check(
            phase,
            "declined thread is absent from candidate API",
            state.get("status") == 404,
            state.get("status"),
        )
        lookup_status, _ = self.install.request("GET", f"/threads/{thread}", token=token)
        search_status, sessions = self.session_list(token)
        # The isolated fixture has no other chats. A subset check could miss
        # stale titles returned under a different ID or a malformed listing.
        expected = [] if new_thread is None else [new_thread]
        listed = (
            [row.get("thread_id") if isinstance(row, dict) else None for row in sessions]
            if isinstance(sessions, list)
            else None
        )
        self.check(
            phase,
            "declined session is absent from direct lookup and the TUI session list",
            lookup_status == 404
            and search_status == 200
            and thread not in expected
            and listed == expected,
            {
                "lookup_status": lookup_status,
                "search_status": search_status,
                "expected_count": len(expected),
                "listed_count": len(listed) if listed is not None else None,
                "next": "check the fresh installation's session index and engagement filter",
            },
        )
        rows = self.target_thread_fingerprint(self.install, phase, thread=thread)
        self.check(
            phase,
            "no declined thread or checkpoint rows in candidate database",
            set(rows) == {"thread", "checkpoints", "blobs", "writes"}
            and all(type(r.get("rows")) is int and r["rows"] == 0 for r in rows.values()),
        )

    def restart_candidate(self, before: dict[str, object]) -> None:
        phase = "candidate-restart"
        install = self.install
        first = self.server_start(install, self.project, "candidate-initial-start")
        self.require(phase, "running candidate belongs to this installation", bool(first))
        code, _ = install.run("candidate-stop", [str(install.launcher), "stop"])
        self.require(phase, "candidate stops", code == 0, code)
        code, _ = install.serve("candidate-restart")
        self.require(phase, "candidate starts again without changing versions", code == 0, code)
        second = self.server_start(install, self.project, "candidate-second-start")
        self.require(
            phase, "Docker reports a different server start time", bool(second) and second != first
        )
        token = install.env.get("DECEPTICON_QUANTUM_API_TOKEN")
        self.require(phase, "installed client token available", bool(token))
        self.require(
            phase, "original conversations available for comparison", bool(before["threads"])
        )
        for thread, saved in before["threads"].items():
            if self.args.start_fresh:
                self.check_excluded_thread(phase, thread, token, new_thread=self.candidate_thread)
                continue
            if self.args.dataset == "conversation":
                self.check_session(phase, thread, QUESTION, token)
            now = self.conversation(install, thread, token)
            self.check(
                phase,
                "imported conversation retains ordered messages",
                now.get("status") == 200
                and bool(saved.get("messages"))
                and now.get("messages") == saved["messages"],
                now.get("status"),
            )
        self.require(
            phase,
            "new conversation has a checkpoint",
            bool(
                self.candidate_thread
                and self.candidate_conversation.get("checkpoint_id")
                and self.candidate_conversation.get("messages")
            ),
        )
        self.check_session(phase, self.candidate_thread, CANDIDATE_QUESTION, token)
        now = self.conversation(install, self.candidate_thread, token)
        self.check(
            phase,
            "new conversation retains its checkpoint and ordered messages",
            now.get("status") == 200 and now == self.candidate_conversation,
            now.get("status"),
        )
        self.check(
            phase,
            "workspace files survive candidate restart",
            not lost_files(before["workspace"], install.home / "workspace"),
        )
        self.check(
            phase,
            "operator settings survive candidate restart",
            not lost_env_keys(before["env"], install.env),
        )
        if self.args.start_fresh:
            self.probe_source_preflight(phase)
        self.source_sha256["after-candidate-restart"] = self.source_hashes(self.project, phase)
        self.check(
            phase,
            "v2 files remain byte-identical",
            bool(self.source_sha256["before"])
            and self.source_sha256["after-candidate-restart"] == self.source_sha256["before"],
        )

    def probe_candidate(self, before: dict[str, object], started: bool, migrated: bool) -> None:
        install = self.install
        env = install.env
        changed = lost_env_keys(before["env"], env)
        self.check("upgrade", ".env keeps every operator value", not changed, changed)
        lost = lost_files(before["workspace"], install.home / "workspace")
        self.check("upgrade", "all seeded workspace files are kept", not lost, lost)
        if not started:
            self.block(
                "upgrade",
                "candidate API responds after startup",
                "not queried because the server did not start",
            )
            return
        token = env.get("DECEPTICON_QUANTUM_API_TOKEN")
        status, _ = install.request("GET", "/ok")
        self.check("upgrade", "GET /ok answers", status == 200, status)
        status, _ = install.request("POST", "/threads/search", {"limit": 10})
        self.check(
            "upgrade",
            "a client without the installed API token is rejected",
            status == 401,
            status,
        )
        status, assistants = install.request(
            "POST", "/assistants/search", {"limit": 100}, token=token
        )
        assistant_id = listed_assistant(assistants)
        if not self.check(
            "upgrade",
            "POST /assistants/search lists a Decepticon assistant with an ID",
            status == 200 and assistant_id is not None,
            status,
        ):
            return
        self.diagnostic(
            "upgrade",
            "assistant inventory before candidate chat",
            assistant_inventory(
                before.get("seed_assistants"), assistants if status == 200 else None
            ),
        )
        for thread, saved in before["threads"].items():
            if self.args.start_fresh:
                self.check_excluded_thread("upgrade", thread, token)
                continue
            if self.args.dataset == "conversation":
                self.check_session("upgrade", thread, QUESTION, token)
            now = self.conversation(install, thread, token)
            self.check(
                "upgrade",
                "saved conversation reads back with the same messages",
                migrated and "messages" in saved and now.get("messages") == saved["messages"],
                now.get("status"),
            )
        status, thread = install.request(
            "POST", "/threads", {"metadata": session_metadata(CANDIDATE_QUESTION)}, token=token
        )
        if not self.check("upgrade", "POST /threads creates a thread", status == 200, status):
            return
        self.candidate_thread = thread["thread_id"]
        status, result = install.request(
            "POST",
            f"/threads/{thread['thread_id']}/runs/wait",
            {
                "assistant_id": assistant_id,
                "input": chat_input(CANDIDATE_QUESTION),
            },
            token=token,
        )
        self.check(
            "upgrade",
            "a new chat run completes",
            status == 200 and exact_chat_reply(result, CANDIDATE_QUESTION),
            {"status": status, "expected": "one human question followed by the exact AI reply"},
        )
        if status == 200:
            self.check_session("upgrade", self.candidate_thread, CANDIDATE_QUESTION, token)
            self.candidate_conversation = self.conversation(install, self.candidate_thread, token)
            self.check(
                "upgrade",
                "candidate chat state reads back before restart",
                self.candidate_conversation.get("status") == 200
                and self.candidate_conversation.get("messages")
                == [["human", CANDIDATE_QUESTION], ["ai", ANSWER]],
                self.candidate_conversation.get("status"),
            )
            raw_status, raw_state = install.request(
                "GET", f"/threads/{self.candidate_thread}/state", token=token
            )
            if raw_status == 200 and isinstance(raw_state, dict):
                values = raw_state.get("values")
                if isinstance(values, dict):
                    self.candidate_state = raw_state
            self.diagnostic(
                "upgrade",
                "candidate state available before restart",
                {
                    "status": raw_status,
                    "available": bool(self.candidate_state),
                    "value_fields": len(self.candidate_state.get("values", {})),
                    "next_count": len(raw_state.get("next", []))
                    if isinstance(raw_state, dict) and isinstance(raw_state.get("next"), list)
                    else 0,
                    "task_count": len(raw_state.get("tasks", []))
                    if isinstance(raw_state, dict) and isinstance(raw_state.get("tasks"), list)
                    else 0,
                },
            )
            self.candidate_target_fingerprint = self.target_thread_fingerprint(install, "upgrade")

    @staticmethod
    def server_start(install: Install, project: str, label: str) -> str | None:
        if (
            install.env.get("DECEPTICON_COMPOSE_PROJECT") != project
            or install.env.get("DECEPTICON_STACK_NAME") != project
        ):
            return None
        code, output = install.run(
            label,
            [
                "docker",
                "inspect",
                "--type",
                "container",
                "--format",
                '{{index .Config.Labels "com.docker.compose.project"}} {{index .Config.Labels "com.docker.compose.service"}} {{.State.Running}} {{.State.StartedAt}}',
                f"decepticon-{project}-langgraph",
            ],
        )
        parts = output.split()
        if (
            code
            or len(parts) != 4
            or parts[:3] != [project, "langgraph", "true"]
            or not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z", parts[3])
        ):
            return None
        return parts[3]

    @staticmethod
    def project_resources(project: str) -> dict[str, list[str]]:
        """Only query a generated Compose namespace, never the host inventory."""
        if not re.fullmatch(r"dcrollback[0-9a-f]{16}[bi]?", project):
            raise ValueError("expected a disposable project name")
        resources = {}
        for kind, args in (
            ("containers", ["ps", "-aq", "--no-trunc"]),
            ("volumes", ["volume", "ls", "-q"]),
            ("networks", ["network", "ls", "-q", "--no-trunc"]),
        ):
            resources[kind] = subprocess.check_output(
                ["docker", *args, "--filter", f"label=com.docker.compose.project={project}"],
                stderr=subprocess.DEVNULL,
                text=True,
                timeout=30,
            ).split()
        return resources

    def prepare_project(self, project: str, install: Install) -> None:
        if (project, install) != (self.project, self.install):
            raise ValueError("unexpected project binding")
        self.require(
            "preflight",
            "disposable project and install path are unused",
            not os.path.lexists(install.root) and not any(self.project_resources(project).values()),
            "choose a fresh disposable project before installation",
        )
        if install is self.install:
            install.root.mkdir(mode=0o700)
        self.prepared[project] = install

    def cleanup(self) -> None:
        for project, install in self.prepared.items():
            try:
                if install.launcher.exists() and (install.home / ".env").exists():
                    env = install.env
                    if any(
                        env.get(key) != project
                        for key in ("DECEPTICON_COMPOSE_PROJECT", "DECEPTICON_STACK_NAME")
                    ):
                        self.check(
                            "cleanup",
                            "launcher belongs to disposable project",
                            False,
                            "project binding changed, refusing launcher stop",
                        )
                    else:
                        code = install.stop("final-stop")
                        if code:
                            self.check(
                                "cleanup", "stop disposable installation", False, {"exit": code}
                            )
            except (OSError, subprocess.SubprocessError, ValueError) as error:
                self.check("cleanup", "stop disposable installation", False, type(error).__name__)
            if self.args.keep:
                continue
            try:
                resources = self.project_resources(project)
                for kind, command in (
                    ("containers", ["rm", "-f"]),
                    ("volumes", ["volume", "rm"]),
                    ("networks", ["network", "rm"]),
                ):
                    if resources[kind]:
                        result = subprocess.run(
                            ["docker", *command, *resources[kind]],
                            stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL,
                            timeout=120,
                        )
                        if result.returncode:
                            self.check(
                                "cleanup",
                                f"remove disposable {kind}",
                                False,
                                {
                                    "exit": result.returncode,
                                    "next": "inspect remaining project resources locally",
                                },
                            )
                remaining = self.project_resources(project)
                self.check(
                    "cleanup",
                    "no disposable project resources remain",
                    not any(remaining.values()),
                    {k: len(v) for k, v in remaining.items()},
                )
            except (OSError, subprocess.SubprocessError, ValueError) as error:
                self.check("cleanup", "verify project cleanup", False, type(error).__name__)

    def run(self) -> int:
        stub = None
        try:
            self.candidate_image_ids = self.inspect_candidate_images()
            stub = self.start_stub()
            self.prepare_project(self.project, self.install)
            self.install_old()
            before = self.seed()
            code, output = self.install.run("old-stop", [str(self.install.launcher), "stop"])
            self.require("seed", "v2.2.2 stops before source hashing", code == 0, output[-600:])
            if self.args.restart_before_upgrade:
                code, _ = self.install.serve("old-serve-again")
                self.require("seed", "v2.2.2 restarts", code == 0)
                for thread, saved in before["threads"].items():
                    self.require(
                        "seed",
                        "restart preserves the original conversation and checkpoint",
                        self.conversation(self.install, thread) == saved,
                    )
                code, output = self.install.run(
                    "old-stop-again", [str(self.install.launcher), "stop"]
                )
                self.require(
                    "seed", "v2.2.2 stops again before source hashing", code == 0, output[-600:]
                )
            self.source_sha256["before"] = self.source_hashes(self.project, "seed")
            self.catalog_source_runs("seed", self.source_sha256["before"])
            self.probe_source_preflight()
            before["env"] = self.install.env
            self.snapshot()
            self.upgrade(before)
        except BaseException as error:
            # The report is written in finally even if an unexpected exception
            # interrupts the run after a successful prefix of checks.
            self.check("harness", "run completed", False, {"error_type": type(error).__name__})
            if not isinstance(error, (RuntimeError, subprocess.SubprocessError, OSError)):
                raise
        finally:
            self.cleanup()
            if stub is not None:
                stub.shutdown()
            outcome, exit_code = self.outcome()
            report = {
                "outcome": outcome,
                "scenario": (
                    "interrupted-v2-restore"
                    if self.args.interrupt_restore is True
                    else "interrupted-forward-upgrade-rollback"
                    if self.args.interrupt_after_migrate is True
                    else "failed-forward-migration-rollback"
                    if self.args.fail_with_existing_target is True
                    else "forward-upgrade"
                ),
                "start_fresh": self.args.start_fresh,
                "dataset": self.args.dataset,
                "workspace": self.args.workspace,
                "restart_before_upgrade": self.args.restart_before_upgrade,
                "candidate_tag": self.args.tag,
                "candidate_local_image_ids": self.candidate_image_ids,
                "v2_source_sha256": self.source_sha256,
                "v2_run_catalog_summary": self.run_catalog_summary,
                "model_stub_host": self.stub_host,
                "root": str(self.install.root),
                "checks": self.checks,
                "diagnostics": self.diagnostics,
            }
            (self.report_dir / "report.json").write_text(json.dumps(report, indent=2) + "\n")
        blocked = sum(c.get("blocked") is True for c in self.checks)
        passed = sum(c.get("passed") is True for c in self.checks)
        print(f"{passed} passed, {len(self.checks) - passed - blocked} failed, {blocked} blocked")
        return exit_code


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--launcher", required=True, help="candidate launcher binary")
    parser.add_argument("--tag", required=True, help="candidate image tag present locally")
    parser.add_argument("--report-dir", required=True)
    parser.add_argument("--dataset", choices=("conversation", "state-only"), default="conversation")
    parser.add_argument("--workspace", choices=("legacy", "unscoped"), default="legacy")
    parser.add_argument("--restart-before-upgrade", action="store_true")
    parser.add_argument(
        "--interrupt-after-migrate",
        action="store_true",
        help="stop after the migration command and prove v2 backup restore through the published launcher/API",
    )
    parser.add_argument(
        "--fail-with-existing-target",
        action="store_true",
        help="refuse an unverified disposable target, then prove v2 backup restore through the published launcher/API",
    )
    parser.add_argument(
        "--interrupt-restore",
        action="store_true",
        help="fail a disposable restore volume, then restore anew and read the published v2 API",
    )
    parser.add_argument("--port-base", type=int, default=31000)
    parser.add_argument("--stub-port", type=int, default=18099)
    parser.add_argument(
        "--stub-host", help="host IPv4 reachable from Docker; default: host route address"
    )
    parser.add_argument("--keep", action="store_true", help="keep containers and volumes")
    parser.add_argument(
        "--start-fresh",
        action="store_true",
        help="decline import at the first prompt in a separate unscoped installation",
    )
    args = parser.parse_args()
    if args.start_fresh and (
        args.workspace != "unscoped"
        or args.dataset != "conversation"
        or args.restart_before_upgrade
        or args.interrupt_after_migrate
        or args.fail_with_existing_target
        or args.interrupt_restore
    ):
        parser.error(
            "--start-fresh requires the forward unscoped conversation fixture without a prior restart"
        )
    if (
        sum((args.interrupt_after_migrate, args.fail_with_existing_target, args.interrupt_restore))
        > 1
    ):
        parser.error("choose one controlled rollback boundary")
    if (
        args.interrupt_after_migrate or args.fail_with_existing_target or args.interrupt_restore
    ) and not 20000 <= args.port_base <= 59895:
        parser.error("controlled rollback needs a port base in 20000..59895")
    return Proof(args).run()


if __name__ == "__main__":
    sys.exit(main())
