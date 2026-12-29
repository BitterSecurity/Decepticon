#!/usr/bin/env python3
"""Verify downloaded candidate configuration and rendered default image identity."""

import hashlib
import json
import re
import shlex
import sys
from pathlib import Path

FILES = ("docker-compose.yml", "config/litellm.yaml", ".env.example")
SERVICES = {
    "litellm": "decepticon-litellm",
    "sandbox": "decepticon-sandbox",
    "langgraph": "decepticon-quantum-agent",
    "time-window-resumer": "decepticon-quantum-agent",
    "skillogy": "decepticon-skillogy",
}
PROFILE_SERVICES = {"openshell-public-web-image": ("decepticon-public-web", "openshell")}
LIVE_LANGGRAPH_SCRIPT = """
test -r /run/secrets/decepticon_litellm_key ||
{ echo 'Quantum model key is unreadable' >&2; exit 1; };
if test -e /var/run/decepticon-ops.sock; then
  test -S /var/run/decepticon-ops.sock &&
  test -r /var/run/decepticon-ops.sock &&
  test -w /var/run/decepticon-ops.sock ||
  { echo 'OpsControl socket is inaccessible to the Quantum runtime user' >&2; exit 1; };
fi;
exec decepticon-quantum-server --host 0.0.0.0 --port 2024
"""
LIVE_LANGGRAPH_COMMAND = "/bin/sh -ec\n" + LIVE_LANGGRAPH_SCRIPT


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def command_parts(value):
    if value is None:
        return []
    if isinstance(value, list):
        parts = []
        for item in value:
            parts.extend(command_parts(item))
        return parts
    return [str(value)]


def command_text(definition):
    return " ".join(
        command_parts(definition.get("entrypoint")) + command_parts(definition.get("command"))
    )


def expand_command_substitutions(text):
    text = text.replace("\\\n", "")
    previous = None
    while previous != text:
        previous = text
        text = re.sub(r"`([^`]*)`", r" \1 ", text)
        text = re.sub(r"\$\$?\(([^)]*)\)", r" \1 ", text)
    return text


def command_words(text):
    try:
        return shlex.split(expand_command_substitutions(text), posix=True)
    except ValueError:
        return None


def command_tokens(text, seen=None):
    if seen is None:
        seen = set()
    if text in seen:
        return []
    seen.add(text)
    words = command_words(text)
    if words is None:
        return None
    tokens = []
    for word in words:
        tokens.append(word.rsplit("/", 1)[-1].lower())
        if any(char.isspace() for char in word):
            nested = command_tokens(word, seen)
            if nested is None:
                return None
            tokens.extend(nested)
    return tokens


def uses_python_runtime(text):
    tokens = command_tokens(text)
    if tokens is None:
        return True
    for name in tokens:
        if name == "python" or name == "python3" or name.startswith("python3."):
            return True
    return False


def rendered_words(text):
    try:
        return shlex.split(text, posix=True)
    except ValueError:
        return None


def has_langgraph_dev(text):
    words = rendered_words(text)
    expected = rendered_words(LIVE_LANGGRAPH_COMMAND)
    if words is None or expected is None:
        return True
    return words != expected


def require_quantum_commands(services):
    langgraph = command_text(services["langgraph"])
    lowered = langgraph.lower()
    if (
        "decepticon-quantum-server" not in lowered
        or has_langgraph_dev(langgraph)
        or uses_python_runtime(langgraph)
    ):
        raise ValueError("candidate command mismatch for langgraph")
    resumer = command_text(services["time-window-resumer"])
    if "decepticon-time-window-resume" not in resumer.lower() or uses_python_runtime(resumer):
        raise ValueError("candidate command mismatch for time-window-resumer")


def verify(root, record, rendered, tag, registry):
    if not re.fullmatch(
        r"v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-rc\.[1-9][0-9]*)?", tag
    ):
        raise ValueError("invalid tag")
    lines = record.read_text().splitlines()
    if lines.count(f"tag {tag}") != 1:
        raise ValueError("candidate tag mismatch")
    assets = []
    images = {}
    for line in lines:
        if line.startswith("github "):
            assets.append(json.loads(line[7:]))
        elif line.startswith("image "):
            _, digest, name = line.split()
            if name in images or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
                raise ValueError("invalid candidate image inventory")
            images[name] = digest
    manifest = root / "config-checksums.txt"
    if assets.count(["config-checksums.txt", "sha256:" + sha(manifest)]) != 1:
        raise ValueError("candidate manifest digest mismatch")
    entries = {}
    for line in manifest.read_text().splitlines():
        match = re.fullmatch(r"([0-9a-f]{64}) [ *](.+)", line)
        if not match or match[2] not in FILES or match[2] in entries:
            raise ValueError("invalid config manifest")
        entries[match[2]] = match[1]
    if set(entries) != set(FILES) or any(sha(root / name) != entries[name] for name in FILES):
        raise ValueError("downloaded config checksum mismatch")
    services = json.loads(rendered.read_text())["services"]
    for service, name in SERVICES.items():
        if service not in services or services[service].get("profiles"):
            raise ValueError(f"missing default service {service}")
        expected = f"{registry}/{name}:{tag[1:]}"
        if services[service].get("image") != expected or name not in images:
            raise ValueError(f"candidate image mismatch for {service}")
    for service, (name, profile) in PROFILE_SERVICES.items():
        expected = f"{registry}/{name}:{tag[1:]}"
        if (
            service not in services
            or profile not in services[service].get("profiles", [])
            or services[service].get("image") != expected
            or name not in images
            or services["langgraph"].get("environment", {}).get("DECEPTICON_PUBLIC_WEB_IMAGE")
            != expected
        ):
            raise ValueError(f"candidate profile image mismatch for {service}")
    require_quantum_commands(services)
    for service, definition in services.items():
        image = definition.get("image", "")
        if (
            not definition.get("profiles")
            and image.startswith(registry + "/decepticon-")
            and service not in SERVICES
        ):
            raise ValueError(f"unexpected default project image: {service}")
    print(
        "Candidate downloaded configs and rendered default project image tags match candidate inventory; registry digests are verified separately by release-candidate.sh."
    )


if __name__ == "__main__":
    try:
        verify(Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4], sys.argv[5])
    except (ValueError, KeyError, OSError, IndexError) as exc:
        sys.exit(f"candidate identity: {exc}")
