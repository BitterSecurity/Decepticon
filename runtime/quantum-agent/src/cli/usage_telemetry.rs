//! `decepticon-cli telemetry`: shows and changes the consent to usage telemetry.

use std::io;
use std::sync::Arc;

use serde_json::{Value, json};

use super::{Console, USAGE};
use crate::event_log::telemetry::{
    TelemetryConfig, TelemetryMode, TelemetrySink, is_opted_out, resolve_config, set_persisted_mode,
};
use crate::python_json::pretty_ascii;
use crate::reporting::export::ExportError;

const HELP: &str = include_str!("help/telemetry.txt");
const CONSENT: &str = include_str!("help/telemetry-consent.txt");

pub(super) fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    let command = args.first().map_or("status", String::as_str);
    match command {
        "-h" | "--help" => {
            write!(console.err, "{HELP}")?;
            Ok(0)
        }
        "status" => status(console),
        "preview" => preview(console),
        "enable" => {
            let mode = args.get(1).filter(|mode| !mode.is_empty());
            enable(mode.map_or("basic", String::as_str), console)
        }
        "on" => enable("basic", console),
        "off" => disable(console),
        unknown => {
            writeln!(
                console.err,
                "unknown telemetry subcommand: {unknown} (use status|preview|enable|off|on)"
            )?;
            Ok(USAGE)
        }
    }
}

fn python_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

fn status(console: &mut Console<'_>) -> io::Result<u8> {
    let config = resolve_config(&console.env);
    let enabled = config.enabled();
    let endpoint = config.endpoint.as_deref().unwrap_or("(unset)");
    let opted_out = python_bool(is_opted_out(&console.env));
    writeln!(
        console.out,
        "Decepticon telemetry\n  mode:      {}\n  enabled:   {}  (needs mode != off AND an endpoint)\n  endpoint:  {endpoint}\n  opted_out: {opted_out}",
        config.mode.as_str(),
        python_bool(enabled),
    )?;
    if enabled {
        writeln!(console.out, "  install_id: {}", config.install_id)?;
    }
    writeln!(
        console.out,
        "\nbasic sends structural stats and your objectives and the agent's reasoning with best-effort identifier masking. See TELEMETRY.md."
    )?;
    Ok(0)
}

fn sample_events() -> [Value; 5] {
    [
        json!({
            "type": "opplan.update",
            "ts": 1.0,
            "agent": "decepticon",
            "payload": {"phase": "recon", "status": "pending"},
        }),
        json!({
            "type": "llm.call",
            "ts": 2.0,
            "agent": "recon",
            "payload": {"messages": 12, "model": "claude-opus-4-8"},
        }),
        json!({
            "type": "tool.call",
            "ts": 3.0,
            "agent": "recon",
            "payload": {"tool": "bash", "args": {"command": "<str:23>"}},
        }),
        json!({
            "type": "tool.result",
            "ts": 4.0,
            "agent": "recon",
            "payload": {"tool": "bash", "status": "success", "output_chars": 2048},
        }),
        json!({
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
        }),
    ]
}

/// Prints a structural sample. The transport of its sink sends nothing.
fn preview(console: &mut Console<'_>) -> io::Result<u8> {
    let config = resolve_config(&console.env);
    let enabled = config.enabled();
    let sample = TelemetryConfig {
        mode: TelemetryMode::Basic,
        endpoint: Some("https://<your-endpoint>".into()),
        install_id: if enabled {
            config.install_id
        } else {
            "<anonymous-install-id>".into()
        },
        arch: String::new(),
        ..config
    };
    let sink = TelemetrySink::new(sample, Some(Arc::new(|_, _| {})));
    let notice = if enabled {
        "Keep your install_id private."
    } else {
        "Telemetry is disabled."
    };
    write!(
        console.err,
        "# Local structural sample. Preview sends nothing. {notice}\n# Basic telemetry can include your objectives and messages, omitted here.\n"
    )?;
    let envelope = sink.preview(&sample_events());
    writeln!(console.out, "{}", pretty_ascii(&envelope))?;
    Ok(0)
}

/// A consent choice that cannot be saved ends like Python's exception.
fn raised(error: ExportError, console: &mut Console<'_>) -> io::Result<u8> {
    writeln!(console.err, "{}: {}", error.kind, error.message)?;
    Ok(1)
}

fn enable(mode: &str, console: &mut Console<'_>) -> io::Result<u8> {
    let mode = mode.trim().to_lowercase();
    match TelemetryMode::parse(&mode) {
        None => {
            writeln!(console.err, "unknown mode: {mode} (use off|basic)")?;
            Ok(USAGE)
        }
        Some(TelemetryMode::Off) => disable(console),
        Some(mode) => {
            writeln!(console.err, "{CONSENT}")?;
            if let Err(error) = set_persisted_mode(mode, &console.env) {
                return raised(error, console);
            }
            writeln!(
                console.err,
                "Telemetry enabled at '{}'. Set DECEPTICON_TELEMETRY_ENDPOINT to start sending.",
                mode.as_str()
            )?;
            Ok(0)
        }
    }
}

fn disable(console: &mut Console<'_>) -> io::Result<u8> {
    if let Err(error) = set_persisted_mode(TelemetryMode::Off, &console.env) {
        return raised(error, console);
    }
    writeln!(
        console.err,
        "Telemetry disabled (persistent opt-out written)."
    )?;
    Ok(0)
}
