mod config;
pub(crate) mod exporter;
mod redact;
mod sanitizer;
mod sink;

use std::sync::{Arc, Mutex, OnceLock};

pub use redact::KnownKind;
pub use sink::{TelemetrySink, session_id_for};

#[cfg(test)]
pub use config::{TelemetryConfig, TelemetryMode, resolve_config};
#[cfg(test)]
pub use exporter::Transport;
#[cfg(test)]
pub use sanitizer::scan_tier_c;

#[cfg(test)]
pub fn test_sink(mode: TelemetryMode, transport: Transport) -> Arc<TelemetrySink> {
    TelemetrySink::new(
        TelemetryConfig {
            mode,
            endpoint: Some("http://127.0.0.1/v1/telemetry".into()),
            install_id: "1e9a73a6-c8bd-4e1e-be02-78f4b11de4e1".into(),
            version: "1.1.13".into(),
            os_name: "linux".into(),
            arch: "x86_64".into(),
        },
        Some(transport),
    )
}

static SINK: OnceLock<Mutex<Option<Arc<TelemetrySink>>>> = OnceLock::new();

fn sink_slot() -> &'static Mutex<Option<Arc<TelemetrySink>>> {
    SINK.get_or_init(|| Mutex::new(None))
}

pub fn get_sink() -> Arc<TelemetrySink> {
    if std::env::var_os("DECEPTICON_TELEMETRY_DISABLE_SINK").is_some() {
        return sink::disabled_sink();
    }
    let Ok(mut slot) = sink_slot().lock() else {
        return sink::disabled_sink();
    };
    if slot.is_none() {
        *slot = Some(sink::sink_from_env());
    }
    slot.as_ref()
        .map(Arc::clone)
        .unwrap_or_else(sink::disabled_sink)
}

#[cfg(test)]
pub fn reset_sink() {
    if let Ok(mut slot) = sink_slot().lock() {
        *slot = None;
    }
}

#[cfg(test)]
mod tests;
