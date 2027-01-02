"""Exercise the built TUI image with a real terminal and no external services.

This proves the packaged Node entrypoint renders and accepts a local command.
It intentionally does not submit an agent request or claim that the backend ran.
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


def visible_tail(raw: bytes) -> str:
    """Keep a bounded, readable terminal excerpt for a failed CI step."""
    value = re.sub(rb"\x1b\][^\x07]*(?:\x07|\x1b\\)", b"", raw[-8192:])
    value = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", value)
    return value.decode("utf-8", errors="replace")[-4096:]


def verify(image: str, timeout: float) -> None:
    image_id = subprocess.check_output(
        ["docker", "image", "inspect", "--format", "{{.Id}}", image], text=True, timeout=15
    ).strip()
    name = f"decepticon-tui-smoke-{os.getpid()}"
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

    def collect_until(markers: tuple[bytes, ...]) -> None:
        while time.monotonic() < deadline:
            if all(marker in output for marker in markers):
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
        missing = [
            marker.decode("ascii", errors="replace") for marker in markers if marker not in output
        ]
        raise AssertionError(f"TUI did not render {missing} before exit or timeout")

    try:
        # The alternate-screen control and header establish the real default
        # TTY route, rather than a package import or a --help code path.
        collect_until((b"\x1b[?1049h", b"Decepticon", b"Conversation"))
        # Ink treats a batched printable string and Return as one input event.
        # Send Return after the command has reached the prompt.
        os.write(master, b"/version")
        collect_until((b"/version",))
        os.write(master, b"\r")
        collect_until((b"CLI runtime: Node",))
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
        print(f"TUI image {image_id}: fullscreen rendered, /version accepted, Ctrl+C exited (0)")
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
    parser.add_argument("image", help="already built local TUI image")
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()
    verify(args.image, args.timeout)


if __name__ == "__main__":
    main()
