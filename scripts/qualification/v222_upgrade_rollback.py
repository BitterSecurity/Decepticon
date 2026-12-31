#!/usr/bin/env python3
"""Upgrade a disposable v2.2.2 install and verify the candidate after restart.

Installs the published v2.2.2 release with its own installer, creates throwaway
data through the running product, upgrades it the way `decepticon update` does
(launcher, Compose file, LiteLLM config and version marker), and restarts the candidate.
Only --round-trip runs the historical reverse probes. Every model reply comes from a stub in this process, so no provider is
called and no engagement runs against a target.

See docs/verification/v222-upgrade-rollback-proof.md for prerequisites.
"""

from __future__ import annotations

import argparse
import fcntl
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


# Only the synthetic conversation and its checkpoint lineage are in scope.
# Keep the destination-local sequence and every execution/approval table out.
CHAT_TABLES = {
    "lgs_thread": "thread_id",
    "checkpoints": "checkpoint_ns, checkpoint_id",
    "checkpoint_blobs": "checkpoint_ns, channel, version",
    "checkpoint_writes": "checkpoint_ns, checkpoint_id, task_id, idx",
}


def chat_projection(thread: str) -> str:
    """Stable PostgreSQL projection for the two isolated installations."""
    thread = str(uuid.UUID(thread))
    fields = []
    for table, order in CHAT_TABLES.items():
        value = "(to_jsonb(t) - 'seq')" if table == "lgs_thread" else "to_jsonb(t)"
        fields.append(
            f"'{table}', (SELECT coalesce(jsonb_agg({value} ORDER BY {order}),'[]'::jsonb) FROM public.{table} t WHERE thread_id='{thread}')"
        )
    return "jsonb_build_object(" + ", ".join(fields) + ")"


def chat_export(thread: str) -> bytes:
    # One statement gives a consistent snapshot. Keep even the encoded
    # projection out of argv, shell expansion, diagnostics and artifacts.
    return f"BEGIN READ ONLY; SELECT encode(convert_to(({chat_projection(thread)})::text,'UTF8'),'hex'); COMMIT;".encode()


def chat_import(thread: str, payload: bytes) -> bytes:
    """Return an insert-only transaction for the disposable recovery database."""
    thread = str(uuid.UUID(thread))
    if (
        not 0 < len(payload) <= 32 * 1024 * 1024
        or len(payload) % 2
        or not re.fullmatch(rb"[0-9a-f]+", payload)
    ):
        raise ValueError("invalid candidate chat envelope")
    conflicts = " OR ".join(
        f"EXISTS(SELECT FROM public.{table} WHERE thread_id='{thread}')" for table in CHAT_TABLES
    )
    inserts = []
    for table in CHAT_TABLES:
        columns = "(thread_id, data, doc, vals)" if table == "lgs_thread" else ""
        selection = "thread_id, data, doc, vals" if table == "lgs_thread" else "*"
        inserts.append(f"""INSERT INTO public.{table} {columns}
            SELECT {selection} FROM jsonb_populate_recordset(NULL::public.{table}, bundle->'{table}')
            WHERE thread_id='{thread}';""")
    return (
        b"""BEGIN;
CREATE TEMP TABLE envelope (body text NOT NULL) ON COMMIT DROP;
COPY envelope FROM STDIN;
"""
        + payload
        + b"\n\\.\n"
        + f"""
LOCK TABLE {", ".join("public." + table for table in CHAT_TABLES)} IN SHARE ROW EXCLUSIVE MODE;
DO $check$
DECLARE bundle jsonb;
BEGIN
    IF current_database() <> 'rollback_copy' THEN RAISE EXCEPTION 'unexpected destination'; END IF;
    IF {conflicts} THEN RAISE EXCEPTION 'candidate thread collision'; END IF;
    SELECT convert_from(decode(body,'hex'),'UTF8')::jsonb INTO STRICT bundle FROM envelope;
    IF jsonb_array_length(bundle->'lgs_thread') IS DISTINCT FROM 1
       OR coalesce(jsonb_array_length(bundle->'checkpoints'),0) < 1
       OR bundle#>>'{{lgs_thread,0,data,status}}' IS DISTINCT FROM 'idle'
    THEN RAISE EXCEPTION 'invalid candidate chat'; END IF;
    {" ".join(inserts)}
    IF {chat_projection(thread)} IS DISTINCT FROM bundle THEN
        RAISE EXCEPTION 'candidate projection mismatch';
    END IF;
END $check$;
COMMIT;
""".encode()
    )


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

    def run(self, label: str, args: list[str], timeout: int = 900) -> tuple[int, str]:
        done = subprocess.run(
            args,
            env=self.process_env(),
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
        self, label: str, args: list[str], key: bytes, timeout: int = 600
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
            if not answered and b"Yes, migrate" in screen:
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
        self.restored = Install(Path(f"/tmp/decepticon-rollback-{suffix}-back"), self.report_dir)
        self.restored_project = f"{self.project}b"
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
        valid = (
            isinstance(catalog, dict)
            and catalog.get("format") == "decepticon-v2.2.2-run-inventory-v1"
            and isinstance(catalog.get("source_files"), list)
            and isinstance(catalog.get("run_rows"), list)
            and isinstance(catalog.get("counter_rows"), list)
            and isinstance(catalog.get("non_json_shapes"), list)
            and all(isinstance(shape, str) for shape in catalog["non_json_shapes"])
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
            "non_json_shapes": catalog.get("non_json_shapes"),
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
            roe = {
                "engagement_name": ENGAGEMENT,
                "machine_enforcement": {
                    "in_scope": [{"pattern": "192.0.2.10", "type": "ip"}],
                    "out_of_scope": [],
                    "authorized_windows": [
                        {"start": "2026-01-01T00:00:00Z", "end": "2027-12-31T00:00:00Z"}
                    ],
                },
            }
            (plan / "roe.json").write_text(json.dumps(roe, indent=2) + "\n")
        (plan.parent / "operator-note.md").write_text("upgrade proof workspace note\n")

    def session_list(self, token: str | None) -> tuple[int, object]:
        """Use the same engagement filter for imported and fresh sessions."""
        return self.install.request(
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
        self, phase: str, thread: str, question: str, token: str | None = None
    ) -> None:
        """Validate both the TUI picker and direct resume, without logging session data."""
        expected = session_metadata(question)
        status, row = self.install.request("GET", f"/threads/{thread}", token=token)
        search_status, rows = self.session_list(token)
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

    # Candidate

    def install_candidate_files(self) -> None:
        install = self.install
        shutil.copy2(self.args.launcher, install.launcher)
        for name in UPGRADED_FILES[:-1]:
            shutil.copy2(REPO / name, install.home / name)
        (install.home / ".version").write_text(self.args.tag + "\n")

    def upgrade(self, before: dict[str, object]) -> None:
        install = self.install
        old = self.report_dir / "old-files"
        for name in UPGRADED_FILES:
            (old / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(install.home / name, old / name)
        shutil.copy2(install.launcher, old / "decepticon")
        self.install_candidate_files()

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
        if self.args.round_trip:
            install.stop("new-stop")
        elif started:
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
        self.block(
            phase,
            "candidate starts after operator review",
            "requires separate interactive review of the original legacy scope",
        )
        return False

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

    # Rollback

    def restored_server_start(self, install: Install, label: str) -> str | None:
        """Identify the running v2 service in the disposable backup project only."""
        if install is not self.restored:
            return None
        return self.server_start(install, self.restored_project, label)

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

    def restart_replayed_chat(self, install: Install, state: dict, previous: str) -> bool:
        """Check the v2 replay across a real stop/start before any follow-up run."""
        phase = "rollback-from-backup"
        code, _ = install.run("replay-stop", [str(install.launcher), "stop"])
        if not self.check(phase, "replayed v2 server stops", code == 0, code):
            return False
        code, _ = install.serve("replay-restart")
        current = self.restored_server_start(install, "replay-after-start") if code == 0 else None
        if not self.check(
            phase,
            "replayed v2 server has a new start time",
            current is not None and current != previous,
            code,
        ):
            return False
        status, after = install.request("GET", f"/threads/{self.candidate_thread}/state")
        if not self.check(
            phase,
            "replayed chat reads back after restart",
            status == 200 and isinstance(after, dict),
            status,
        ):
            return False
        before_values = state.get("values")
        after_values = after.get("values")
        if not self.check(
            phase,
            "both replay snapshots have values",
            isinstance(before_values, dict) and isinstance(after_values, dict),
        ):
            return False

        def checkpoint(snapshot):
            cp = snapshot.get("checkpoint")
            if not isinstance(cp, dict) or cp.get("thread_id") != self.candidate_thread:
                return None
            key = cp.get("checkpoint_id")
            return key if isinstance(key, str) and key.strip() else None

        def exact(a, b):
            # Python equality alone accepts False == 0 and True == 1.
            return json.dumps(a, sort_keys=True) == json.dumps(b, sort_keys=True)

        prior = checkpoint(state)
        messages = before_values.get("messages")
        results = {
            "same_checkpoint": prior is not None
            and prior == checkpoint(after)
            and exact(state["checkpoint"], after["checkpoint"]),
            "same_messages": isinstance(messages, list)
            and bool(messages)
            and exact(messages, after_values.get("messages")),
            "same_values": exact(before_values, after_values),
            "idle": all(
                snapshot.get(k) == [] for snapshot in (state, after) for k in ("next", "tasks")
            ),
            "authorization_false": all(
                values.get("authorization_confirmed") is False
                for values in (before_values, after_values)
            ),
        }
        self.diagnostic(phase, "v2 replay after restart", results)
        return self.check(
            phase,
            "v2 replay retains checkpoint, messages and values without approval or pending work",
            all(results.values()),
            results,
        )

    def probe_reverse_state(self, install: Install) -> None:
        """Try the pinned v2 bulk-state API only in the isolated backup restore."""
        values = self.candidate_state.get("values")
        if not self.candidate_thread or not isinstance(values, dict):
            self.check(
                "rollback-from-backup", "candidate snapshot available for isolated replay", False
            )
            self.diagnostic(
                "rollback-from-backup",
                "v2 accepts candidate current state through its public API",
                {"available": False},
            )
            return
        if not self.check(
            "rollback-from-backup",
            "replay input is the unscoped synthetic chat without an approval claim",
            install is self.restored
            and self.args.workspace == "unscoped"
            and values.get("authorization_confirmed", False) is False
            and self.candidate_state.get("next") == []
            and self.candidate_state.get("tasks") == []
            and isinstance(values.get("messages"), list)
            and len(values["messages"]) == 2
            and all(isinstance(m, dict) for m in values["messages"])
            and [[m.get("type"), m.get("content")] for m in values["messages"]]
            == [["human", CANDIDATE_QUESTION], ["ai", ANSWER]],
        ):
            return
        previous = self.restored_server_start(install, "replay-before-create")
        if not self.check(
            "rollback-from-backup",
            "replay uses the isolated running v2 server",
            previous is not None,
        ):
            return
        status, _ = install.request(
            "POST",
            "/threads",
            {
                "thread_id": self.candidate_thread,
                "metadata": {"graph_id": "decepticon"},
                "supersteps": [
                    {
                        "updates": [
                            {
                                "values": values,
                                "as_node": "SearchRuntimeMiddleware.after_model",
                            }
                        ]
                    }
                ],
            },
        )
        read_status, state = (0, None)
        # Pinned langgraph-api 0.10.0 returns 201 when it created the thread
        # but its bulk state update failed. Read that partial result too.
        if status in (200, 201):
            read_status, state = install.request("GET", f"/threads/{self.candidate_thread}/state")
        read_values = state.get("values") if isinstance(state, dict) else None
        input_messages = values.get("messages")
        output_messages = read_values.get("messages") if isinstance(read_values, dict) else None

        def message_projection(messages: object) -> list[list[object]] | None:
            if not isinstance(messages, list) or not all(
                isinstance(message, dict) for message in messages
            ):
                return None
            return [[message.get("type"), message.get("content")] for message in messages]

        input_projection = message_projection(input_messages)
        output_projection = message_projection(output_messages)
        shared_fields = (
            values.keys() & read_values.keys() if isinstance(read_values, dict) else set()
        )
        input_only = (
            values.keys() - read_values.keys() if isinstance(read_values, dict) else values.keys()
        )
        read_only = read_values.keys() - values.keys() if isinstance(read_values, dict) else set()

        def empty_state_value(value: object) -> bool:
            return value is None or value == [] or value == {} or value == ""

        self.diagnostic(
            "rollback-from-backup",
            "v2 accepts candidate current state through its public API",
            {
                "available": True,
                "create_status": status,
                "partial_create": status == 201,
                "read_status": read_status,
                "input_fields": len(values),
                "read_fields": len(read_values) if isinstance(read_values, dict) else 0,
                "input_only_fields": len(input_only),
                "input_only_nonempty_fields": sum(
                    not empty_state_value(values[key]) for key in input_only
                ),
                # Never reflect extension-defined keys or state values.
                "input_only_nonempty_field_names": sorted(
                    key if key == "skills_metadata" else "other"
                    for key in input_only
                    if not empty_state_value(values[key])
                ),
                "read_only_fields": len(read_only),
                "read_only_nonempty_fields": sum(
                    not empty_state_value(read_values[key]) for key in read_only
                ),
                "read_only_nonempty_field_names": sorted(
                    key if key == "authorization_confirmed" else "other"
                    for key in read_only
                    if not empty_state_value(read_values[key])
                ),
                "changed_shared_nonmessage_fields": sum(
                    values[key] != read_values[key] for key in shared_fields if key != "messages"
                ),
                "next_equal": isinstance(state, dict)
                and state.get("next") == self.candidate_state.get("next"),
                "tasks_equal": isinstance(state, dict)
                and state.get("tasks") == self.candidate_state.get("tasks"),
                "values_equal": read_values == values,
                "messages_equal": (
                    isinstance(read_values, dict) and output_messages == input_messages
                ),
                "message_content_equal": bool(input_projection)
                and output_projection == input_projection,
            },
        )
        if not self.check(
            "rollback-from-backup",
            "explicit replay creates the complete synthetic conversation",
            status == 200
            and read_status == 200
            and bool(input_projection)
            and output_projection == input_projection,
            {"create_status": status, "read_status": read_status},
        ):
            return
        if not self.restart_replayed_chat(install, state, previous):
            return
        search_status, assistants = install.request("POST", "/assistants/search", {"limit": 100})
        agent = (
            next(
                (
                    item.get("assistant_id")
                    for item in assistants
                    if isinstance(item, dict) and item.get("graph_id") == "decepticon"
                ),
                None,
            )
            if search_status == 200 and isinstance(assistants, list)
            else None
        )
        run_status, _ = (0, None)
        if agent:
            run_status, _ = install.request(
                "POST",
                f"/threads/{self.candidate_thread}/runs/wait",
                {"assistant_id": agent, "input": chat_input()},
            )
        after_status, after_state = (0, None)
        if run_status == 200:
            after_status, after_state = install.request(
                "GET", f"/threads/{self.candidate_thread}/state"
            )
        after_values = after_state.get("values") if isinstance(after_state, dict) else None
        after_projection = message_projection(
            after_values.get("messages") if isinstance(after_values, dict) else None
        )
        self.diagnostic(
            "rollback-from-backup",
            "v2 continues the reverse-probed candidate conversation",
            {
                "assistant_status": search_status,
                "assistant_available": bool(agent),
                "run_status": run_status,
                "read_status": after_status,
                "prior_content_preserved": bool(after_projection)
                and after_projection[: len(input_projection)] == input_projection,
                "new_messages_added": bool(after_projection)
                and len(after_projection) > len(input_projection),
                "answer_visible": bool(after_projection)
                and any(
                    message[1] == ANSWER for message in after_projection[len(input_projection) :]
                ),
            },
        )

        self.check(
            "rollback-from-backup",
            "restarted replay keeps both turns in order without approval",
            run_status == 200
            and after_status == 200
            and isinstance(after_values, dict)
            and after_values.get("authorization_confirmed") is False
            and after_projection == input_projection + [["human", QUESTION], ["ai", ANSWER]],
            {"run_status": run_status, "read_status": after_status},
        )

    def verify_old(self, phase: str, install: Install, before: dict[str, object]) -> None:
        code, output = install.serve(f"{phase}-serve")
        if not self.check(phase, "v2.2.2 `serve` starts again", code == 0, output[-900:]):
            return
        for thread, saved in before["threads"].items():
            now = self.conversation(install, thread)
            self.check(
                phase,
                "saved conversation is identical",
                "messages" in saved and now == saved,
                now.get("status"),
            )
        if self.candidate_thread:
            restored = self.conversation(install, self.candidate_thread)
            expected = self.candidate_conversation.get("messages")
            self.check(
                phase,
                "candidate message roles, order and content survive rollback",
                self.candidate_conversation.get("status") == 200
                and bool(expected)
                and restored.get("status") == 200
                and restored.get("messages") == expected,
                {
                    "status": restored.get("status"),
                    "messages_match": restored.get("messages") == expected,
                },
            )
            if phase == "rollback-in-place" and self.candidate_target_fingerprint:
                retained = self.target_thread_fingerprint(install, phase)
                self.check(
                    phase,
                    "candidate PostgreSQL row fingerprints remain stable during v2 rollback",
                    retained == self.candidate_target_fingerprint
                    and retained["thread"]["rows"] == 1
                    and retained["checkpoints"]["rows"] > 0,
                    "candidate target row or checkpoint set changed",
                )
            if phase == "rollback-from-backup" and restored.get("status") == 404:
                self.probe_reverse_state(install)
        status, thread = install.request(
            "POST", "/threads", {"metadata": {"graph_id": "decepticon"}}
        )
        self.check(phase, "v2.2.2 accepts new writes", status == 200, status)
        if phase == "rollback-in-place" and status == 200:
            self.rollback_thread = thread["thread_id"]
            status, _ = install.request(
                "POST",
                f"/threads/{self.rollback_thread}/state",
                {
                    "values": {
                        "messages": [
                            {"type": "human", "content": ROLLBACK_QUESTION},
                            {"type": "ai", "content": ANSWER},
                        ]
                    },
                    "as_node": "SearchRuntimeMiddleware.after_model",
                },
            )
            self.check(phase, "v2.2.2 saves a rollback-era conversation", status == 200, status)
            if status == 200:
                self.rollback_conversation = self.conversation(install, self.rollback_thread)
                self.check(
                    phase,
                    "v2.2.2 reads back the rollback-era conversation",
                    self.rollback_conversation.get("status") == 200
                    and self.rollback_conversation.get("messages")
                    == [["human", ROLLBACK_QUESTION], ["ai", ANSWER]],
                    self.rollback_conversation.get("status"),
                )
        lost = lost_files(before["workspace"], install.home / "workspace")
        self.check(phase, "workspace files are kept", not lost, lost)
        code, output = install.run(f"{phase}-stop", [str(install.launcher), "stop"])
        self.require(phase, "v2.2.2 stops after rollback checks", code == 0, output[-600:])

    def rollback_in_place(self, before: dict[str, object]) -> None:
        old = self.report_dir / "old-files"
        for name in UPGRADED_FILES:
            shutil.copy2(old / name, self.install.home / name)
        shutil.copy2(old / "decepticon", self.install.launcher)
        self.source_sha256["in-place-rollback"] = self.source_hashes(
            self.project, "rollback-in-place"
        )
        self.require(
            "rollback-in-place",
            "v2 source files are byte-identical before restart",
            self.source_sha256["in-place-rollback"] == self.source_sha256["before"],
        )
        changed = lost_env_keys(before["env"], self.install.env)
        self.check("rollback-in-place", ".env keeps every operator value", not changed, changed)
        self.verify_old("rollback-in-place", self.install, before)

    def combine_chat(self, docker, container: str) -> bytes | None:
        phase = "rollback-import"
        if not self.check(
            phase,
            "candidate and rollback threads are distinct",
            bool(self.candidate_thread) and self.candidate_thread != self.rollback_thread,
        ):
            return None
        source = docker(
            "exec",
            "-i",
            f"decepticon-{self.project}-postgres",
            "sh",
            "-ec",
            'PGPASSWORD="$POSTGRES_PASSWORD" exec psql -XAtq -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d decepticon_quantum',
            data=chat_export(self.candidate_thread),
        )
        if not self.check(
            phase,
            "candidate chat exported in a single read-only snapshot",
            source.returncode == 0 and not source.stderr,
        ):
            return None
        payload = source.stdout.strip()
        try:
            transaction = chat_import(self.candidate_thread, payload)
        except ValueError:
            self.check(phase, "bounded candidate projection", False)
            return None
        args = (
            "exec",
            "-i",
            container,
            "psql",
            "-XAtq",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            "postgres",
            "-d",
            "rollback_copy",
        )
        written = docker(*args, data=transaction)
        if not self.check(
            phase,
            "candidate thread and checkpoint rows copied atomically to the isolated database",
            written.returncode == 0 and not written.stderr,
        ):
            return None
        duplicate = docker(*args, data=transaction)
        if not self.check(
            phase,
            "duplicate candidate import refused",
            duplicate.returncode == 3
            and bool(
                re.search(rb"^ERROR:\s+candidate thread collision\r?$", duplicate.stderr, re.M)
            ),
        ):
            return None
        return payload

    def rehearse_rollback_import(self, current: dict[str, str]) -> None:
        """Migrate the recovered v2 generation to a private, disposable database."""
        phase = "rollback-import"
        baseline = self.source_sha256["before"]
        retry = ".langgraph_retry_counter.pckl"
        if not self.check(
            phase,
            "rollback import is bound to a verified synthetic conversation",
            set(current) == set(baseline) == set(SOURCE_FILES)
            and all(
                re.fullmatch("[0-9a-f]{64}", v) for v in [*current.values(), *baseline.values()]
            )
            and self.rollback_conversation.get("messages")
            == [["human", ROLLBACK_QUESTION], ["ai", ANSWER]]
            and self.rollback_conversation.get("status") == 200
            and bool(self.rollback_thread),
        ):
            return
        expected = {**current, retry: baseline[retry]}
        thread = str(uuid.UUID(self.rollback_thread))
        image = self.candidate_image_ids[
            f"ghcr.io/bittersecurity/decepticon-quantum-agent:{self.args.tag}"
        ]
        # A fresh password and journal keys keep this test independent of both installations.
        keys = (
            "POSTGRES_PASSWORD",
            "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX",
            "QUANTUM_STORE_JOURNAL_KEY_HEX",
            "QUANTUM_CRON_AUTH_KEY_HEX",
        )
        env = self.install.process_env()
        env.update({name: secrets.token_hex(32) for name in keys})

        def docker(*args, data=None):
            return subprocess.run(
                ["docker", *args],
                env=env,
                capture_output=True,
                input=data,
                timeout=120,
                check=False,
            )

        # The pinned PG17 image creates an anonymous data volume. Never use
        # either installation's database, network, credentials or host ports.
        created = docker(
            "create",
            "--pull=never",
            "--network",
            "none",
            "--env",
            "POSTGRES_PASSWORD",
            "--env",
            "POSTGRES_DB=rollback_copy",
            "postgres:17-alpine",
        )
        if not self.check(
            phase,
            "isolated restore database created",
            created.returncode == 0
            and bool(re.fullmatch(rb"[0-9a-f]{64}", created.stdout.strip())),
        ):
            return
        container = created.stdout.strip().decode("ascii")
        combined = None
        try:
            for operation in ("migrate", "verify"):
                # Start a new PostgreSQL process against the same private volume.
                started = docker("start", container)
                if not self.check(
                    phase, f"database starts for {operation}", started.returncode == 0
                ):
                    return
                ready = docker(
                    "exec",
                    container,
                    "sh",
                    "-ec",
                    "for n in $(seq 1 45); do pg_isready -h 127.0.0.1 -U postgres -d rollback_copy && exit 0; sleep 1; done; exit 1",
                )
                if not self.check(
                    phase, f"database accepts connections for {operation}", ready.returncode == 0
                ):
                    return
                # Reconstruct in a new tmpfs on each invocation. Verify both
                # input manifests and the exact bytes passed to the importer.
                manifest = "".join(
                    f"{hashes[name]}  /{root}/{name}\n"
                    for root, hashes in (
                        ("baseline", baseline),
                        ("source", current),
                        ("stage", expected),
                    )
                    for name in SOURCE_FILES
                )
                options = (
                    "?options=-cdefault_transaction_read_only%3Don" if operation == "verify" else ""
                )
                command = (
                    "umask 077; "
                    'for name do test -f "/source/$name" && test ! -L "/source/$name" || exit 2; '
                    'cp "/source/$name" "/stage/$name"; done; '
                    f"test -f /baseline/{retry}; test ! -L /baseline/{retry}; cp /baseline/{retry} /stage/{retry}; "
                    "sha256sum --check --status -; "
                    f'exec python_checkpoint_migrate {operation} /stage "postgresql://postgres:${{POSTGRES_PASSWORD}}@127.0.0.1:5432/rollback_copy{options}"'
                )
                result = docker(
                    "run",
                    "--rm",
                    "--interactive",
                    "--pull=never",
                    "--user",
                    "0:0",
                    "--network",
                    f"container:{container}",
                    "--tmpfs",
                    "/stage:rw,noexec,nosuid,nodev,mode=0700",
                    "--mount",
                    f"type=volume,src={self.restored_project}_langgraph_data,dst=/baseline,readonly",
                    "--mount",
                    f"type=volume,src={self.project}_langgraph_data,dst=/source,readonly",
                    *(arg for key in keys for arg in ("--env", key)),
                    "--entrypoint",
                    "/bin/sh",
                    image,
                    "-ec",
                    command,
                    "restore",
                    *SOURCE_FILES,
                    data=manifest.encode(),
                )
                expected_output = (
                    b"migration receipt verified; live assistant and cron state authenticated\n"
                )
                if operation == "migrate":
                    expected_output += b"migrated database rollback_copy\nmigrated-readable 2\nempty-written 0\nunsupported 0\nSOURCE not modified\ndefault Compose not switched\nresume uses Quantum POST /threads/{thread_id}/runs\n"
                if not self.check(
                    phase,
                    f"{operation} recovered v2 copy with its own receipt",
                    result.returncode == 0
                    and result.stdout == expected_output
                    and not result.stderr,
                    self.planner_failure(result.stderr, result.returncode)
                    if result.returncode
                    else "unexpected helper output",
                ):
                    return
                if operation == "migrate":
                    if self.args.workspace == "unscoped":
                        combined = self.combine_chat(docker, container)
                        if combined is None:
                            return
                    stopped = docker("stop", container)
                    if not self.check(
                        phase,
                        "isolated database stops before independent verification",
                        stopped.returncode == 0,
                    ):
                        return
            if combined is not None:
                saved = docker(
                    "exec",
                    "-i",
                    container,
                    "psql",
                    "-XAtq",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-U",
                    "postgres",
                    "-d",
                    "rollback_copy",
                    data=chat_export(self.candidate_thread),
                )
                self.check(
                    phase,
                    "restarted recovery database retains every projected candidate row",
                    saved.returncode == 0 and not saved.stderr and saved.stdout.strip() == combined,
                )
                reference = self.retained_reference()
                if not self.check(
                    phase, "original candidate API reference available", reference is not None
                ):
                    return
                readback = docker(
                    "run",
                    "--rm",
                    "--interactive",
                    "--pull=never",
                    "--network",
                    f"container:{container}",
                    "--env",
                    "POSTGRES_PASSWORD",
                    "--entrypoint",
                    "/bin/sh",
                    image,
                    "-ec",
                    'exec python_checkpoint_migrate check-retained-chat "postgresql://postgres:${POSTGRES_PASSWORD}@127.0.0.1:5432/rollback_copy?options=-cdefault_transaction_read_only%3Don"',
                    data=reference,
                )
                self.check(
                    phase,
                    "combined copy decodes original candidate messages and skills after restart",
                    self.retained_match(readback),
                )
            result = docker(
                "exec",
                "-i",
                container,
                "psql",
                "-XAtq",
                "-v",
                "ON_ERROR_STOP=1",
                "-U",
                "postgres",
                "-d",
                "rollback_copy",
                data=f"SELECT vals->'messages' FROM lgs_thread WHERE thread_id = '{thread}';".encode(),
            )
            try:
                rows = json.loads(result.stdout)
                messages = (
                    [[m["type"], m["content"]] for m in rows] if isinstance(rows, list) else None
                )
            except (ValueError, KeyError, TypeError):
                messages = None
            self.check(
                phase,
                "restarted isolated database retains the rollback conversation in order",
                result.returncode == 0 and messages == self.rollback_conversation["messages"],
            )
        except subprocess.TimeoutExpired:
            self.check(phase, "isolated rollback import completed in time", False)
        finally:
            # Only the immutable ID returned by this invocation can be removed.
            docker("stop", container)
            removed = docker("rm", "--volumes", container)
            self.check(
                phase,
                "disposable database and its anonymous volume removed",
                removed.returncode == 0,
            )

    def probe_reentry(self) -> None:
        """Use the still-pristine restored source before v2 opens that copy."""
        phase = "reentry-plan"
        install = self.install
        current = self.source_hashes(self.project, phase)
        self.source_sha256["after-v2-write"] = current
        self.catalog_source_runs(phase, current)
        self.probe_source_preflight(phase)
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
        code, _ = install.run(
            "plan-postgres", [*compose, "up", "-d", "--wait", "--no-deps", "postgres"]
        )
        try:
            if not self.check(phase, "isolated PostgreSQL starts for planning", code == 0, code):
                return
            if self.args.dataset == "conversation":
                recovery = self.run_reentry_plan(recovery=True)
                self.check(
                    phase,
                    "temporary and staged rollback copies pass ordinary preflight with one verified baseline counter",
                    recovery == "temporary counter recovery verified",
                    recovery,
                )
            result = self.run_reentry_plan()
            self.check(
                phase,
                "one independent rollback thread, no new runs and 11 system versions to preserve"
                + (
                    ", keeping 18 target description versions separate"
                    if self.args.workspace == "unscoped"
                    else ""
                ),
                result == "registration history identified",
                result,
            )
            if self.args.workspace == "unscoped":
                retained = self.run_reentry_plan(retained=True)
                self.check(
                    phase,
                    "latest candidate root checkpoint still decodes to the original messages and skill metadata",
                    retained == "retained chat verified",
                    retained,
                )
            if (
                self.args.dataset == "conversation"
                and recovery == "temporary counter recovery verified"
                and result == "registration history identified"
                and (self.args.workspace == "legacy" or retained == "retained chat verified")
            ):
                self.rehearse_rollback_import(current)
            if self.candidate_target_fingerprint:
                self.check(
                    phase,
                    "candidate rows still match after planning",
                    self.target_thread_fingerprint(install, phase)
                    == self.candidate_target_fingerprint,
                )
        finally:
            # Match v2 stop (compose down). A stopped v2 container still carries
            # the old service configuration hash into the candidate startup.
            # Only remove this probe's service, never its named data volume.
            code, _ = install.run("plan-stop", [*compose, "down", "postgres"])
            self.require(phase, "planner database stops", code == 0, code)
        for project, expected in (
            (self.project, current),
            (self.restored_project, self.source_sha256["before"]),
        ):
            self.require(
                phase,
                "source hashes match after planning",
                self.source_hashes(project, phase) == expected,
            )

    def retained_reference(self) -> bytes | None:
        cp = self.candidate_state.get("checkpoint")
        values = self.candidate_state.get("values")
        if (
            not self.candidate_thread
            or not isinstance(cp, dict)
            or cp.get("thread_id") != self.candidate_thread
            or cp.get("checkpoint_ns") != ""
            or not cp.get("checkpoint_id")
            or not isinstance(values, dict)
            or not values.get("messages")
            or not values.get("skills_metadata")
        ):
            return None
        reference = json.dumps(
            {
                "thread_id": self.candidate_thread,
                "checkpoint_id": cp["checkpoint_id"],
                "messages": values["messages"],
                "skills_metadata": values["skills_metadata"],
            },
            ensure_ascii=False,
        ).encode()
        if len(reference) > 4 * 1024 * 1024:
            return None
        return reference

    @staticmethod
    def retained_match(done) -> bool:
        return (
            done.returncode == 0
            and not done.stderr
            and done.stdout
            == b"retained root checkpoint matches candidate messages and skill metadata\n"
        )

    def run_reentry_plan(self, *, recovery: bool = False, retained: bool = False) -> str:
        keys = (
            "QUANTUM_ASSISTANT_JOURNAL_KEY_HEX",
            "QUANTUM_STORE_JOURNAL_KEY_HEX",
            "QUANTUM_CRON_AUTH_KEY_HEX",
            "POSTGRES_PASSWORD",
        )
        reference = None
        if retained:
            keys = ("POSTGRES_PASSWORD",)
            reference = self.retained_reference()
            if recovery or reference is None:
                return "missing candidate checkpoint reference"
        settings = self.install.env
        if not all(settings.get(key) for key in keys):
            return "missing planner configuration"
        env = self.install.process_env()
        env.update({key: settings[key] for key in keys})
        # The harness generates a hex password. Expand it only inside the helper
        # container, never in host process arguments or the uploaded report.
        action = "check-retry-recovery" if recovery else "plan-reentry"
        if retained:
            action = "check-retained-chat"
            inputs = ["--interactive"]
        else:
            action += " /baseline /source"
            inputs = [
                "--mount",
                f"type=volume,src={self.restored_project}_langgraph_data,dst=/baseline,readonly",
                "--mount",
                f"type=volume,src={self.project}_langgraph_data,dst=/source,readonly",
            ]
        target = (
            '"postgresql://decepticon:${POSTGRES_PASSWORD}@127.0.0.1:5432/'
            'decepticon_quantum?options=-cdefault_transaction_read_only%3Don"'
        )
        command = f"exec python_checkpoint_migrate {action} {target}"
        if recovery:
            inputs.extend(["--tmpfs", "/output:rw,noexec,nosuid,nodev,mode=0700"])
            command = (
                f"set -e; python_checkpoint_migrate {action} {target}; "
                f"copy=$(python_checkpoint_migrate stage-retry-recovery /baseline /source {target} /output); "
                'exec python_checkpoint_migrate preflight "/output/$copy"'
            )
        try:
            done = subprocess.run(
                [
                    "docker",
                    "run",
                    "--rm",
                    "--pull=never",
                    "--user",
                    "0:0",
                    "--network",
                    f"container:decepticon-{self.project}-postgres",
                    *inputs,
                    *(arg for key in keys for arg in ("--env", key)),
                    "--entrypoint",
                    "/bin/sh",
                    f"ghcr.io/bittersecurity/decepticon-quantum-agent:{self.args.tag}",
                    "-c",
                    command,
                ],
                env=env,
                cwd=self.install.root,
                stdin=None if retained else subprocess.DEVNULL,
                input=reference,
                capture_output=True,
                timeout=120,
                check=False,
            )
        except subprocess.TimeoutExpired:
            return "planner timed out"
        if retained:
            if self.retained_match(done):
                return "retained chat verified"
            for reason in (
                "invalid retained chat reference",
                "retained root checkpoint identity differs",
                "retained messages differ",
                "retained skill metadata differs",
                "cannot open retained checkpoint store",
                "cannot read retained checkpoint",
                "retained root checkpoint is missing",
            ):
                if (
                    done.returncode != 0
                    and done.stderr.strip() == f"python_checkpoint_migrate: {reason}".encode()
                ):
                    return reason
            return "retained chat verification failed"
        if recovery:
            if done.returncode != 0:
                return self.planner_failure(done.stderr, done.returncode)
            if (
                done.stdout
                == b"temporary copy passed preflight with 1 baseline counter(s); no source or target writes\n"
                b"SOURCE is decodable and eligible; target was not contacted\n"
                and not done.stderr
            ):
                return "temporary counter recovery verified"
            return "unexpected recovery result"
        expected = (
            b"re-entry plan: 1 independent new thread(s), 0 terminal run(s); no re-entry writes"
        )
        if done.returncode == 0:
            registration = b"preserve 11 re-registered system version(s) separately"
            if self.args.workspace == "unscoped":
                registration = (
                    b"keep 18 target description version(s) separately; no shared current selection\n"
                    + registration
                )
            elif self.args.workspace != "legacy":
                return "unexpected workspace"
            if not done.stderr and done.stdout.strip() == registration + b"\n" + expected:
                return "registration history identified"
            return "unexpected plan"
        # Only expose bounded aggregate counts and schema-defined labels.
        if len(done.stderr) <= 1024:
            label = rb"(?:created_at|updated_at|versions|history_length|ordinal|version|config|recursion_limit|context|metadata|name|description|value|schedule|other|order|membership|duplicates)"
            summary = (
                rb"[0-9]{1,10}/[0-9]{1,10}/[0-9]{1,10}\[(?:"
                + label
                + rb"(?:,"
                + label
                + rb"){0,17})?\]"
            )
            target = b"python_checkpoint_migrate: target assistants="
            advice = b"; preserve both histories and review changes before re-entry"
            history = rb" versions added=[0-9]{1,10} missing=[0-9]{1,10} modified=[0-9]{1,10}"
            if re.fullmatch(target + summary + history + advice, done.stderr.strip()):
                return (
                    done.stderr.strip().removeprefix(b"python_checkpoint_migrate: ").decode("ascii")
                )
            if done.stderr.strip().startswith(target):
                return "invalid target diagnostic"
            prefix = b"python_checkpoint_migrate: SOURCE changed outside independent threads: "
            if re.fullmatch(
                prefix + b"assistants=" + summary + b" items=" + summary + b" crons=" + summary,
                done.stderr.strip(),
            ):
                return done.stderr.strip()[len(prefix) :].decode("ascii")
            if done.stderr.strip().startswith(prefix):
                return "invalid collection diagnostic"
        for reason in (
            "SOURCE changed outside independent threads; re-entry is unsupported",
            "duplicate target comparison key",
            "cannot read target assistant records",
            "invalid target assistant record",
            "cannot read target assistant versions",
            "invalid target assistant version",
            "target assistant validation failed",
            "cannot connect to target for assistant comparison",
            "cannot open target assistant snapshot",
            "cannot close target assistant snapshot",
            "baseline thread changed during rollback",
            "baseline run changed during rollback",
            "new SOURCE thread collides with target data",
            "new SOURCE run collides with target data",
            "SOURCE has no independent new threads",
            "SOURCE differs from migration receipt",
            "target database has another session; stop writers first",
        ):
            if done.stderr.strip() == f"python_checkpoint_migrate: {reason}".encode():
                return reason
        return self.planner_failure(done.stderr, done.returncode)

    @staticmethod
    def planner_failure(stderr: bytes, code: int) -> str:
        """Report fixed categories only. Decoder errors may embed paths, IDs or payloads."""
        prefix = b"python_checkpoint_migrate: "
        if stderr.startswith(prefix):
            for marker in (
                "mutable pickle alias changed after reference",
                "mutable pickle DUP cannot preserve aliases",
                "unknown NEWOBJ arguments are not empty",
                "unsupported defaultdict factory",
                "unresolved global",
                "unsupported pickle opcode",
                "unsupported pickle reduce",
                "unknown or missing source file",
                "unsupported key",
                "unverified writes on a leaf checkpoint",
                "unsupported thread(s)",
                "checkpoint storage has an unmatched thread",
                "checkpoint blob has no matching version",
                "typed checkpoint msgpack did not decode",
                "checkpoint version has no blob",
                "checkpoint write task ID differs from key",
                "SOURCE checkpoint is newer than the target checkpoint clock",
                "retry recovery requires unchanged runs and an empty counter file",
                "baseline run changed during rollback",
                "baseline retry file changed during recovery",
                "rollback copy differs from SOURCE",
                "recovered copy differs from the verified rollback data",
                "SOURCE changed during retry recovery",
                "orphan retry counter",
                "terminal run has no saved claim counter",
                "non-success or unknown run",
                "terminal run metadata or kwargs is not plain JSON",
                "typed checkpoint kind",
                "duplicate ops thread ID",
                "checkpoint writes have no matching checkpoint",
                "unsupported custom assistant identity or graph",
                "checkpoint",
                "terminal run",
                "retry counter",
                "assistant",
                "cron",
                "SOURCE is live",
                "SOURCE has not changed since migration",
                "target schema",
                "migration intent",
                "migration receipt",
                "read-only transaction",
                "cannot connect",
                "error connecting",
                "permission denied",
                "decode failed",
            ):
                if marker.encode() in stderr[len(prefix) :]:
                    source = next(
                        (name for name in SOURCE_FILES if f"/{name}: ".encode() in stderr), None
                    )
                    return f"planner refused: {marker}" + (f" ({source})" if source else "")
            return "planner refused: unmapped helper error"
        return f"unclassified planner failure (exit {code})"

    def rollback_from_backup(self, before: dict[str, object]) -> None:
        self.prepare_project(self.restored_project, self.restored)
        code, output = self.install.run(
            "restore",
            [
                "bash",
                str(SNAPSHOT_HELPER),
                "restore",
                str(self.install.root / "backups/pre-upgrade"),
                str(self.restored.root),
                self.restored_project,
                str(self.args.port_base + 1000),
            ],
        )
        if self.check(
            "rollback-from-backup", "backup restores into a fresh root", code == 0, output[-900:]
        ):
            self.source_sha256["backup-rollback"] = self.source_hashes(
                self.restored_project, "rollback-from-backup"
            )
            self.require(
                "rollback-from-backup",
                "restored v2 source files are byte-identical before restart",
                self.source_sha256["backup-rollback"] == self.source_sha256["before"],
            )
            if self.rollback_conversation.get("status") == 200:
                self.probe_reentry()
            self.verify_old("rollback-from-backup", self.restored, before)

    def recover_candidate_after_rollback(self) -> None:
        """Test whether the original project's retained Quantum state reopens."""
        candidate_valid = self.candidate_conversation.get("status") == 200 and bool(
            self.candidate_conversation.get("messages")
        )
        rollback_valid = self.rollback_conversation.get("status") == 200 and bool(
            self.rollback_conversation.get("messages")
        )
        if not (candidate_valid or rollback_valid):
            return
        self.source_sha256["before-candidate-return"] = self.source_hashes(
            self.project, "candidate-return"
        )
        self.install_candidate_files()
        code, output = self.install.serve("candidate-return-serve")
        if not self.check(
            "candidate-return",
            "candidate starts again on the original project",
            code == 0,
            {
                "exit": code,
                "reason": next(
                    (
                        reason
                        for reason in (
                            "SOURCE differs from migration receipt",
                            "postgres Compose configuration changed",
                            "cannot verify migrated Quantum checkpoints",
                            "migrated Quantum checkpoint verification failed",
                            "existing workspace scope needs explicit operator approval",
                        )
                        if reason in output
                    ),
                    "unclassified" if code else "started",
                ),
            },
        ):
            return
        token = self.install.env.get("DECEPTICON_QUANTUM_API_TOKEN")
        if candidate_valid:
            now = self.conversation(self.install, self.candidate_thread, token)
            self.check(
                "candidate-return",
                "candidate-only conversation remains readable after an in-place rollback",
                now.get("status") == 200 and now == self.candidate_conversation,
                now.get("status"),
            )
        if rollback_valid:
            now = self.conversation(self.install, self.rollback_thread, token)
            self.check(
                "candidate-return",
                "v2 rollback-era conversation remains readable after re-upgrade",
                now.get("status") == 200
                and now.get("messages") == self.rollback_conversation["messages"],
                now.get("status"),
            )
        code, output = self.install.run(
            "candidate-return-stop", [str(self.install.launcher), "stop"]
        )
        self.require(
            "candidate-return",
            "candidate stops before v2 source hashing",
            code == 0,
            output[-600:],
        )
        self.source_sha256["after-candidate-return"] = self.source_hashes(
            self.project, "candidate-return"
        )
        self.check(
            "candidate-return",
            "v2 source files are byte-identical after candidate re-entry",
            self.source_sha256["after-candidate-return"]
            == self.source_sha256["before-candidate-return"],
        )

    @staticmethod
    def project_resources(project: str) -> dict[str, list[str]]:
        """Only query a generated Compose namespace, never the host inventory."""
        if not re.fullmatch(r"dcrollback[0-9a-f]{16}b?", project):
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
        if (project, install) not in (
            (self.project, self.install),
            (self.restored_project, self.restored),
        ):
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
            if self.args.round_trip:
                self.rollback_in_place(before)
                self.rollback_from_backup(before)
                self.recover_candidate_after_rollback()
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
                "scenario": "historical-round-trip" if self.args.round_trip else "forward-upgrade",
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
    parser.add_argument(
        "--round-trip",
        action="store_true",
        help="run historical reverse probes instead of candidate restart",
    )
    parser.add_argument("--restart-before-upgrade", action="store_true")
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
        args.round_trip
        or args.workspace != "unscoped"
        or args.dataset != "conversation"
        or args.restart_before_upgrade
    ):
        parser.error(
            "--start-fresh requires the forward unscoped conversation fixture without a prior restart"
        )
    return Proof(args).run()


if __name__ == "__main__":
    sys.exit(main())
