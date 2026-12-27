#!/usr/bin/env python3
"""A stand-in for `node rea.mjs mcp`: an MCP server on standard input and output.

FAKE_REA names a directory with `scenario.json`. It lists the tools and the
replies that differ from the ones below. Every message received is appended to
`log.jsonl` there. The parity test runs it below the Python service, and the Rust
tests run it below the Rust one.
"""

import hashlib
import json
import os
import sys
from pathlib import Path

ROOT = Path(os.environ["FAKE_REA"])
SCENARIO = json.loads((ROOT / "scenario.json").read_text(encoding="utf-8"))
REPLIES = {name: list(replies) for name, replies in SCENARIO.get("replies", {}).items()}


def text(value, **extra):
    return {"content": [{"type": "text", "text": json.dumps(value)}], **extra}


def usual_reply(name, arguments):
    if name == "open_binary":
        digest = hashlib.sha256(Path(arguments["path"]).read_bytes()).hexdigest()
        value = {"result": {"sha256": digest}}
        return text(value, structuredContent=value)
    if name == "binary_session":
        rows = [
            {"name": tool["name"], "available": tool["name"] not in SCENARIO.get("missing", [])}
            for tool in SCENARIO["tools"]
        ]
        return text({"result": {"tool_availability": rows}})
    if name == "export_evidence_bundle":
        bundle = SCENARIO.get("bundle", '{"records": [{"evidence_id": "ev-1"}]}')
        Path(arguments["path"]).write_text(bundle, encoding="utf-8")
        return text({"ok": True})
    value = {"tool": name, "arguments": arguments}
    return text(value, structuredContent=value)


def send(message):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
    sys.stdout.flush()


def answer(message):
    method, params = message["method"], message.get("params", {})
    if method == "initialize":
        version = SCENARIO.get("protocol", params["protocolVersion"])
        info = {"name": "rea", "version": "6.3.0"}
        return {"protocolVersion": version, "capabilities": {"tools": {}}, "serverInfo": info}
    if method == "tools/list":
        pages = SCENARIO.get("pages", [SCENARIO["tools"]])
        at = int(params.get("cursor", 0))
        more = {"nextCursor": str(at + 1)} if at + 1 < len(pages) else {}
        return {"tools": pages[at], **more}
    replies = REPLIES.get(params["name"])
    reply = replies.pop(0) if replies else None
    return usual_reply(params["name"], params.get("arguments") or {}) if reply is None else reply


def main():
    with (ROOT / "log.jsonl").open("a", encoding="utf-8") as log:
        for line in sys.stdin:
            log.write(line)
            log.flush()
            message = json.loads(line)
            if "method" not in message or "id" not in message:
                continue
            reply = answer(message)
            if reply == "exit":
                return
            for before in reply.pop("before", []):
                if "line" in before:
                    print(before["line"], flush=True)
                else:
                    send(before)
            if "error" in reply:
                send({"id": message["id"], "error": reply["error"]})
            else:
                send({"id": message["id"], "result": reply})
        env = {name: os.environ.get(name) for name in SCENARIO.get("env", [])}
        log.write(json.dumps({"closed": env, "argv": sys.argv[1:]}) + "\n")


main()
