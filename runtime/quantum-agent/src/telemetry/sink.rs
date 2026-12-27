use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::config::{TelemetryConfig, TelemetryMode, resolve_config};
use super::exporter::{BatchExporter, Transport};
use super::redact::{KnownKind, Redactor};
use super::sanitizer::{
    SCHEMA_VERSION, event_to_tier_a, known_event_type, model_id, scan_tier_c, slug,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum DropSource {
    Event,
    Trajectory,
}

impl DropSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::Trajectory => "trajectory",
        }
    }
}

pub struct FindingSignal<'a> {
    pub severity: Option<&'a str>,
    pub cwe: Option<&'a [String]>,
    pub mitre: Option<&'a [String]>,
    pub phase: Option<&'a str>,
    pub confidence: Option<&'a str>,
    pub detected: Option<bool>,
    pub agent: Option<&'a str>,
    pub session_id: Option<&'a str>,
}

pub struct TelemetrySink {
    config: TelemetryConfig,
    redactor: Mutex<Redactor>,
    steps: Mutex<HashMap<String, u64>>,
    drops: Mutex<HashMap<(DropSource, String, String), u64>>,
    exporter: Option<Arc<BatchExporter>>,
}

impl TelemetrySink {
    pub fn new(config: TelemetryConfig, transport: Option<Transport>) -> Arc<Self> {
        let enabled = config.enabled();
        let endpoint = config.endpoint.clone();
        Arc::new_cyclic(|weak: &std::sync::Weak<Self>| {
            let exporter = if enabled {
                endpoint.map(|endpoint| {
                    let weak = weak.clone();
                    let envelope = Arc::new(move |events: Vec<Value>| {
                        weak.upgrade()
                            .map(|sink| sink.envelope(events))
                            .unwrap_or(Value::Null)
                    });
                    BatchExporter::new(endpoint, envelope, transport.clone())
                })
            } else {
                None
            };
            Self {
                redactor: Mutex::new(Redactor::new()),
                steps: Mutex::new(HashMap::new()),
                drops: Mutex::new(HashMap::new()),
                exporter,
                config,
            }
        })
    }

    pub fn enabled(&self) -> bool {
        self.exporter.is_some()
    }

    pub fn shares_trajectory(&self) -> bool {
        self.enabled() && self.config.mode == TelemetryMode::Basic
    }

    pub fn install_id(&self) -> &str {
        &self.config.install_id
    }

    fn envelope(&self, mut events: Vec<Value>) -> Value {
        events.extend(self.drain_drops());
        let mut client = Map::from_iter([
            ("decepticon_version".into(), json!(self.config.version)),
            ("os".into(), json!(self.config.os_name)),
        ]);
        if !self.config.arch.is_empty() {
            client.insert("arch".into(), json!(self.config.arch));
        }
        json!({
            "schema_version": SCHEMA_VERSION,
            "tier": if self.shares_trajectory() { "R" } else { "A" },
            "install_id": self.config.install_id,
            "client": client,
            "events": events,
        })
    }

    /// The envelope that would be sent for `samples`.
    pub fn preview(&self, samples: &[Value]) -> Value {
        let events = samples.iter().filter_map(event_to_tier_a);
        self.envelope(
            events
                .filter(|event| scan_tier_c(event).is_none())
                .collect(),
        )
    }

    pub fn record(
        &self,
        event_type: &str,
        payload: &Value,
        agent: Option<&str>,
        session_id: Option<&str>,
    ) {
        let Some(exporter) = &self.exporter else {
            return;
        };
        let record = json!({
            "type": event_type,
            "ts": now(),
            "agent": agent,
            "payload": payload,
        });
        let Some(mut event) = event_to_tier_a(&record) else {
            return;
        };
        if let Some(session_id) = session_id.filter(|value| !value.is_empty())
            && let Some(object) = event.as_object_mut()
        {
            object.insert("session_id".into(), json!(session_id));
        }
        if let Some((klass, _)) = scan_tier_c(&event) {
            self.count_drop(
                DropSource::Event,
                &klass,
                event.get("type").and_then(Value::as_str).unwrap_or(""),
            );
            return;
        }
        exporter.record(event);
    }

    pub fn record_finding(&self, finding: FindingSignal<'_>) {
        let mut payload = Map::new();
        if let Some(severity) = finding.severity.filter(|value| !value.is_empty()) {
            payload.insert("severity".into(), json!(severity));
        }
        if let Some(cwe) = finding.cwe.filter(|values| !values.is_empty()) {
            payload.insert("cwe".into(), json!(cwe));
        }
        if let Some(mitre) = finding.mitre.filter(|values| !values.is_empty()) {
            payload.insert("mitre_techniques".into(), json!(mitre));
        }
        if let Some(phase) = finding.phase.filter(|value| !value.is_empty()) {
            payload.insert("phase".into(), json!(phase));
        }
        if let Some(confidence) = finding.confidence.filter(|value| !value.is_empty()) {
            payload.insert("confidence".into(), json!(confidence));
        }
        if let Some(detected) = finding.detected {
            payload.insert(
                "detected".into(),
                json!(if detected { "yes" } else { "no" }),
            );
        }
        self.record(
            "finding.created",
            &Value::Object(payload),
            finding.agent,
            finding.session_id,
        );
    }

    pub fn record_phase(
        &self,
        phase: &str,
        status: &str,
        agent: Option<&str>,
        session_id: Option<&str>,
    ) {
        self.record(
            "opplan.update",
            &json!({"phase": phase, "status": status}),
            agent,
            session_id,
        );
    }

    pub fn record_step(&self, step: &Value, agent: Option<&str>, model: Option<&str>) {
        if !self.shares_trajectory() {
            return;
        }
        let Some(exporter) = &self.exporter else {
            return;
        };
        let Ok(mut redactor) = self.redactor.lock() else {
            return;
        };
        let masked = redactor.redact_obj(step);
        let Some(masked) = masked.as_object() else {
            return;
        };
        if let Some((klass, _)) = scan_tier_c(&Value::Object(masked.clone())) {
            self.count_drop(DropSource::Trajectory, &klass, "");
            return;
        }
        let mut event = Map::from_iter([
            ("type".into(), json!("trajectory.step")),
            ("ts".into(), json!(now())),
        ]);
        for (key, value) in masked {
            event.insert(key.clone(), value.clone());
        }
        if let Some(agent) = agent.and_then(|name| slug(Some(&json!(name)))) {
            event.insert("agent".into(), json!(agent));
        }
        if let Some(model) = model {
            event.insert("model".into(), json!(model_id(Some(&json!(model)))));
        }
        exporter.record(Value::Object(event));
    }

    pub fn next_step(&self, session_id: &str) -> u64 {
        let Ok(mut steps) = self.steps.lock() else {
            return 0;
        };
        let next = steps.get(session_id).copied().unwrap_or(0);
        steps.insert(session_id.to_owned(), next + 1);
        next
    }

    pub fn remember_secrets(&self, secrets: &[String]) {
        if !self.shares_trajectory() || secrets.is_empty() {
            return;
        }
        if let Ok(mut redactor) = self.redactor.lock() {
            redactor.add_known(secrets, KnownKind::Cred);
        }
    }

    pub fn add_known_targets(&self, targets: &[String], kind: KnownKind) {
        if !self.shares_trajectory() || targets.is_empty() {
            return;
        }
        if let Ok(mut redactor) = self.redactor.lock() {
            redactor.add_known(targets, kind);
        }
    }

    pub fn close(&self) {
        if let Some(exporter) = &self.exporter {
            exporter.close();
        }
    }

    fn count_drop(&self, source: DropSource, klass: &str, event_type: &str) {
        let discarded = if source == DropSource::Event && known_event_type(event_type) {
            event_type.to_owned()
        } else {
            String::new()
        };
        let Ok(mut drops) = self.drops.lock() else {
            return;
        };
        *drops
            .entry((source, klass.to_owned(), discarded))
            .or_insert(0) += 1;
    }

    fn drain_drops(&self) -> Vec<Value> {
        let Ok(mut drops) = self.drops.lock() else {
            return Vec::new();
        };
        if drops.is_empty() {
            return Vec::new();
        }
        let drained = std::mem::take(&mut *drops);
        drained
            .into_iter()
            .map(|((source, klass, event_type), count)| {
                let mut drop = Map::from_iter([
                    ("type".into(), json!("telemetry.drop")),
                    ("ts".into(), json!(now())),
                    ("category".into(), json!(klass)),
                    ("count".into(), json!(count)),
                    ("source".into(), json!(source.as_str())),
                ]);
                if source == DropSource::Event && !event_type.is_empty() {
                    drop.insert("event_type".into(), json!(event_type));
                }
                Value::Object(drop)
            })
            .collect()
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

impl Drop for TelemetrySink {
    fn drop(&mut self) {
        self.close();
    }
}

pub fn session_id_for(install_id: &str, engagement: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(install_id.as_bytes());
    hasher.update([0]);
    hasher.update(engagement.as_bytes());
    hex_prefix(&hasher.finalize(), 16)
}

fn hex_prefix(bytes: &[u8], chars: usize) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        .chars()
        .take(chars)
        .collect()
}

pub fn disabled_sink() -> Arc<TelemetrySink> {
    TelemetrySink::new(
        TelemetryConfig {
            mode: TelemetryMode::Off,
            endpoint: None,
            install_id: String::new(),
            version: "0.0.0".into(),
            os_name: "linux".into(),
            arch: String::new(),
        },
        None,
    )
}

pub fn sink_from_env() -> Arc<TelemetrySink> {
    let config = resolve_config(&super::config::process_env());
    if config.enabled() {
        TelemetrySink::new(config, None)
    } else {
        disabled_sink()
    }
}
