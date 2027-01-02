"""Exercise the packaged TUI through a real terminal.

The default mode uses an isolated Docker image and a local command. Compose
mode checks the TUI's live LangGraph connection after the backend is healthy.
Neither mode submits an agent request.
"""

import argparse
import fcntl
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import termios
import time


def plain_output(raw: bytes) -> bytes:
    """Remove terminal styling before checking user-visible status text."""
    value = re.sub(rb"\x1b\][^\x07]*(?:\x07|\x1b\\)", b"", raw)
    value = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", value)
    return value


def visible_tail(raw: bytes) -> str:
    """Keep a bounded, readable terminal excerpt for a failed CI step."""
    return plain_output(raw[-8192:]).decode("utf-8", errors="replace")[-4096:]


def verify(image: str | None, compose_service: str | None, timeout: float) -> None:
    name = f"decepticon-tui-smoke-{os.getpid()}"
    if compose_service:
        command = [
            "docker",
            "compose",
            "run",
            "--rm",
            "--no-deps",
            "--pull",
            "never",
            "--name",
            name,
            "-e",
            "DECEPTICON_MOUSE=0",
            "-e",
            "DECEPTICON_TELEMETRY=off",
            compose_service,
        ]
        source = f"Compose service {compose_service}"
    else:
        assert image is not None
        image_id = subprocess.check_output(
            ["docker", "image", "inspect", "--format", "{{.Id}}", image],
            text=True,
            timeout=15,
        ).strip()
        command = [
            "docker",
            "run",
            "--rm",
            "--pull=never",
            "--name",
            name,
            "-it",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges:true",
            "--tmpfs",
            "/tmp:rw,nosuid,size=16m",
            "--tmpfs",
            "/decepticon-home:rw,nosuid,size=16m",
            "-e",
            "TERM=xterm-256color",
            "-e",
            "HOME=/decepticon-home",
            "-e",
            "DECEPTICON_HOME=/decepticon-home",
            "-e",
            "DECEPTICON_API_URL=http://127.0.0.1:9",
            "-e",
            "DECEPTICON_MOUSE=0",
            "-e",
            "DECEPTICON_TELEMETRY=off",
            image,
        ]
        source = f"image {image_id}"

    pid, master = pty.fork()
    if pid == 0:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 35, 120, 0, 0))
        os.execvp(command[0], command)

    output = bytearray()
    status: int | None = None
    deadline = time.monotonic() + timeout

    def reap() -> int | None:
        nonlocal status
        if status is None:
            child, result = os.waitpid(pid, os.WNOHANG)
            if child:
                status = result
        return status

    def collect_until(
        markers: tuple[bytes, ...],
        since: int = 0,
        plain: bool = False,
        any_marker: bool = False,
    ) -> None:
        def seen() -> bytes:
            data = bytes(output[since:])
            return plain_output(data) if plain else data

        while time.monotonic() < deadline:
            visible = seen()
            found = [marker in visible for marker in markers]
            if any(found) if any_marker else all(found):
                return
            ready, _, _ = select.select([master], [], [], 0.2)
            if ready:
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    chunk = b""
                if chunk:
                    output.extend(chunk)
                    if len(output) > 2_000_000:
                        raise AssertionError("TUI emitted more than 2 MB of terminal output")
                elif reap() is not None:
                    break
            elif reap() is not None:
                break
        missing = [marker.decode("ascii", errors="replace") for marker in markers]
        raise AssertionError(f"TUI did not render {missing} before exit or timeout")

    try:
        # The alternate-screen control and header establish the real default
        # TTY route, rather than a package import or a --help code path.
        collect_until((b"\x1b[?1049h", b"Decepticon", b"Conversation"))
        # Ink treats a batched printable string and Return as one input event.
        # Send Return after the command has reached the prompt.
        local_command = b"/status" if compose_service else b"/version"
        expected = b"LangGraph: connected" if compose_service else b"CLI runtime: Node"
        attempts = 6 if compose_service else 1
        for attempt in range(attempts):
            start = len(output)
            os.write(master, local_command)
            collect_until((local_command,), since=start)
            start = len(output)
            os.write(master, b"\r")
            if compose_service:
                states = (
                    b"LangGraph: connected",
                    b"LangGraph: connecting",
                    b"LangGraph: disconnected",
                )
                collect_until(states, since=start, plain=True, any_marker=True)
                visible = plain_output(bytes(output[start:]))
                if b"LangGraph: connected" in visible:
                    break
                if attempt + 1 < attempts:
                    time.sleep(1)
            else:
                collect_until((expected,), since=start)
                break
        else:
            raise AssertionError("TUI did not report a connected LangGraph service")
        os.write(master, b"\x03")
        while time.monotonic() < deadline and reap() is None:
            ready, _, _ = select.select([master], [], [], 0.2)
            if ready:
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    chunk = b""
                output.extend(chunk)
                if len(output) > 2_000_000:
                    raise AssertionError("TUI emitted more than 2 MB of terminal output")
        if reap() is None:
            raise AssertionError("TUI did not exit after idle Ctrl+C")
        exit_code = os.waitstatus_to_exitcode(status)
        if exit_code != 0:
            raise AssertionError(f"TUI exit status was {exit_code}, expected 0")
        print(
            f"TUI {source}: fullscreen rendered, {local_command.decode()} returned "
            f"{expected.decode()}, Ctrl+C exited (0)"
        )
    except Exception:
        print(visible_tail(output), file=sys.stderr)
        raise
    finally:
        if reap() is None:
            os.kill(pid, signal.SIGTERM)
            for _ in range(10):
                if reap() is not None:
                    break
                time.sleep(0.1)
            if reap() is None:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
        os.close(master)
        try:
            subprocess.run(
                ["docker", "rm", "-f", name], check=False, capture_output=True, timeout=10
            )
        except subprocess.TimeoutExpired:
            print(f"warning: timed out removing TUI smoke container {name}", file=sys.stderr)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("image", nargs="?", help="already built local TUI image")
    source.add_argument("--compose-service", help="already built Compose TUI service")
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()
    verify(args.image, args.compose_service, args.timeout)


if __name__ == "__main__":
    main()
