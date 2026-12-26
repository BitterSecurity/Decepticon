"""``decepticon-cli telemetry`` — inspect and control usage telemetry.

Subcommands:

* ``status``          show the resolved consent mode, endpoint, and anonymous id
* ``preview``         print the EXACT payload that would be sent for a sample run
                      (transparency before any data leaves the machine)
* ``enable``          give explicit consent for basic; prints the full
                      disclosure and persists the choice. ``research`` is
                      accepted as the old name for basic.
* ``off``             persistently opt out (honored by every run)
* ``on``              alias for ``enable basic``
"""

from __future__ import annotations

import json
import sys

from decepticon.telemetry.config import (
    TelemetryConfig,
    TelemetryMode,
    is_opted_out,
    parse_mode,
    resolve_config,
    set_persisted_mode,
)
from decepticon.telemetry.sink import TelemetrySink

_CONSENT_NOTICE = """\
Decepticon usage telemetry — what you are consenting to share:

  basic     Structural stats (event type, agent, tool, status, bucketed
            sizes, model id, OS, version, finding classification, OPPLAN
            progress) PLUS reasoning steps: the objectives and messages you
            write, the agent's chain-of-thought and tactic rationale, the
            commands it runs, and the observations.

Basic telemetry includes the objectives and messages you write.
Identifiers are masked (10.0.0.5 -> <HOST_1>, creds -> <CRED_1>).
Masking is best-effort: recognized identifiers become placeholders,
a step that still looks like an identifier is dropped, and other
names or details in free text can remain. Your IP is dropped at the
gateway. If an engagement cannot tolerate that, use off.

Run `decepticon-cli telemetry preview` to see an example payload.
DO_NOT_TRACK=1 or `telemetry off` disables everything.
"""

_SAMPLE_EVENTS = [
    {
        "type": "opplan.update",
        "ts": 1.0,
        "agent": "decepticon",
        "payload": {"phase": "recon", "status": "pending"},
    },
    {
        "type": "llm.call",
        "ts": 2.0,
        "agent": "recon",
        "payload": {"messages": 12, "model": "claude-opus-4-8"},
    },
    {
        "type": "tool.call",
        "ts": 3.0,
        "agent": "recon",
        "payload": {"tool": "bash", "args": {"command": "<str:23>"}},
    },
    {
        "type": "tool.result",
        "ts": 4.0,
        "agent": "recon",
        "payload": {"tool": "bash", "status": "success", "output_chars": 2048},
    },
    {
        "type": "finding.created",
        "ts": 5.0,
        "agent": "exploit",
        "payload": {
            "severity": "high",
            "phase": "initial-access",
            "confidence": "verified",
            "detected": "no",
            "cwe": ["CWE-89"],
            "mitre_techniques": ["T1190"],
        },
    },
]


def _status(cfg: TelemetryConfig) -> int:
    print("Decepticon telemetry")
    print(f"  mode:      {cfg.mode.value}")
    print(f"  enabled:   {cfg.enabled}  (needs mode != off AND an endpoint)")
    print(f"  endpoint:  {cfg.endpoint or '(unset)'}")
    print(f"  opted_out: {is_opted_out()}")
    if cfg.enabled:
        print(f"  install_id: {cfg.install_id}")
    print(
        "\nbasic sends structural stats and your objectives and the"
        " agent's reasoning with best-effort identifier masking. See TELEMETRY.md."
    )
    return 0


def _preview(cfg: TelemetryConfig) -> int:
    mode = cfg.mode if cfg.mode is not TelemetryMode.OFF else TelemetryMode.BASIC
    preview_cfg = TelemetryConfig(
        mode=mode,
        endpoint=cfg.endpoint or "https://<your-endpoint>",
        install_id=cfg.install_id if cfg.enabled else "<anonymous-install-id>",
        version=cfg.version,
        os_name=cfg.os_name,
    )
    sink = TelemetrySink(preview_cfg, transport=lambda _u, _b: None)
    print(f"# Exact payload that would be sent (tier {mode.value}):", file=sys.stderr)
    print(json.dumps(sink.preview(_SAMPLE_EVENTS), indent=2))
    return 0


def _enable(arg: str | None) -> int:
    raw = (arg or "basic").strip().lower()
    mode = parse_mode(raw)
    if mode is None:
        print(f"unknown mode: {raw} (use off|basic)", file=sys.stderr)
        return 2
    if mode is TelemetryMode.OFF:
        return _off()
    print(_CONSENT_NOTICE, file=sys.stderr)
    set_persisted_mode(mode)
    print(
        f"Telemetry enabled at '{mode.value}'. Set DECEPTICON_TELEMETRY_ENDPOINT to start sending.",
        file=sys.stderr,
    )
    return 0


def _off() -> int:
    set_persisted_mode(TelemetryMode.OFF)
    print("Telemetry disabled (persistent opt-out written).", file=sys.stderr)
    return 0


def main(argv: list[str] | None = None) -> int:
    args = list(argv if argv is not None else sys.argv[1:])
    sub = args[0] if args else "status"

    if sub in {"-h", "--help"}:
        print(__doc__, file=sys.stderr)
        return 0
    if sub == "status":
        return _status(resolve_config())
    if sub == "preview":
        return _preview(resolve_config())
    if sub == "enable":
        return _enable(args[1] if len(args) > 1 else None)
    if sub == "on":
        return _enable("basic")
    if sub == "off":
        return _off()
    print(
        f"unknown telemetry subcommand: {sub} (use status|preview|enable|off|on)", file=sys.stderr
    )
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
