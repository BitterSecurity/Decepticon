"""``decepticon-cli telemetry`` — inspect and control usage telemetry.

Subcommands:

* ``status``          show the mode and endpoint, plus the installation ID when
                      sharing is active. Keep this output private.
* ``preview``         show a local sample of structural events only
                      (basic telemetry can also include your objectives and messages)
* ``enable``          give explicit consent for basic; prints the full
                      disclosure and persists the choice. ``research`` is
                      accepted as the old name for basic.
* ``off``             save an opt-out for this local profile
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

_OPT_OUT_SCOPE = (
    "Requests to your model provider and optional LangSmith tracing have separate settings."
)

_CONSENT_NOTICE = f"""\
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
names or details in free text can remain. If an engagement cannot
tolerate that, use off.

With the default endpoint, telemetry goes through BitterSecurity's
Cloudflare Worker to its PostHog project. The Worker drops your IP.
The maintainers use the data to improve Decepticon and build training
sets for future agents.

The code sets no retention period for events or training exports.
Turning sharing off does not delete data already sent. See TELEMETRY.md.

Run `decepticon-cli telemetry preview` for a sample of structural events only.
DO_NOT_TRACK=1 or `telemetry off` stops Decepticon usage telemetry.
{_OPT_OUT_SCOPE}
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
    sys.stderr.write(
        "Keep this output private. It can include your telemetry endpoint and installation ID.\n"
    )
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
    notice = "Keep your install_id private." if cfg.enabled else "Telemetry is disabled."
    sys.stderr.write(
        f"# Local structural sample. Preview sends nothing. {notice}\n"
        "# Basic telemetry can include your objectives and messages, omitted here.\n"
    )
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
    sys.stderr.write(
        f"Saved '{mode.value}' as your telemetry preference. "
        "Run `decepticon-cli telemetry status` to check whether sharing is active.\n"
    )
    return 0


def _off() -> int:
    set_persisted_mode(TelemetryMode.OFF)
    sys.stderr.write(
        "Telemetry disabled for this local profile.\n"
        "If you reinstall with a fresh profile, review your sharing choice again.\n"
        f"{_OPT_OUT_SCOPE}\n"
        "Turning sharing off does not delete data already sent.\n"
        "Any existing install_id stays on this device. Keep it private.\n"
        "See TELEMETRY.md for deletion requests.\n"
    )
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
