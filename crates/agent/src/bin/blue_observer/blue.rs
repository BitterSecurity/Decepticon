use std::fmt;
use std::marker::PhantomData;
use std::time::Duration;

use chrono::{DateTime, FixedOffset, Utc};
use reqwest::{Client, redirect::Policy};
use serde::de::{self, DeserializeOwned, MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::policy::Read;

const LOOPBACK: &str = "http://127.0.0.1:";
const MAX_BODY: usize = 256 * 1024;
const SCHEMA: &str = "invalid Blue response";

pub async fn observe(read: Read) -> Result<Value, &'static str> {
    match read {
        Read::Sources { limit } | Read::Events { limit, .. } | Read::Incidents { limit }
            if !(1..=100).contains(&limit) =>
        {
            return Err("invalid Blue page limit");
        }
        _ => {}
    }

    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|_| "Blue client unavailable")?;

    match read {
        Read::Status => status(&client).await,
        Read::Sources { limit } => {
            let Object(page): Object<Sources> =
                get(&client, sensor_port()?, &format!("/sources?limit={limit}")).await?;
            validate_page_size(page.sources.len(), limit, page.has_more)?;
            Ok(json!(page))
        }
        Read::Events { after, limit } => {
            let Object(page): Object<Events> = get(
                &client,
                sensor_port()?,
                &format!("/events?after={after}&limit={limit}"),
            )
            .await?;
            validate_page_size(page.events.len(), limit, page.has_more)?;
            let mut cursor = after;
            for Object(event) in &page.events {
                if event.seq <= cursor {
                    return Err(SCHEMA);
                }
                cursor = event.seq;
            }
            if page.next_after != cursor {
                return Err(SCHEMA);
            }
            Ok(json!(page))
        }
        Read::Incidents { limit } => {
            let Object(page): Object<Incidents> = get(
                &client,
                monitor_port()?,
                &format!("/incidents?limit={limit}"),
            )
            .await?;
            validate_page_size(page.incidents.len(), limit, page.has_more)?;
            Ok(json!(page))
        }
    }
}

fn validate_page_size(count: usize, limit: u8, has_more: Option<bool>) -> Result<(), &'static str> {
    let limit = usize::from(limit);
    if count > limit || (has_more == Some(true) && count != limit) {
        return Err(SCHEMA);
    }
    Ok(())
}

async fn status(client: &Client) -> Result<Value, &'static str> {
    let sensor_endpoint = sensor_port();
    let monitor_endpoint = monitor_port();
    let (sensor_result, monitor_result) = tokio::join!(
        get_metrics::<SensorMetrics>(client, sensor_endpoint),
        get_metrics::<MonitorMetrics>(client, monitor_endpoint),
    );
    if sensor_result.is_err() && monitor_result.is_err() {
        if sensor_endpoint.is_err() || monitor_endpoint.is_err() {
            return Err("Check BLUE_SENSOR_URL and BLUE_MONITOR_URL. Use http://127.0.0.1:PORT.");
        }
        return Err("Blue sensor and monitor unavailable");
    }

    let sensor = sensor_result.as_ref().ok();
    let monitor = monitor_result.as_ref().ok();
    let watch_enabled = monitor.map(|metrics| metrics.watch_enabled);
    let watch_retrying_windows = monitor.and_then(|metrics| metrics.watch_retrying_windows);
    let watch_degraded =
        watch_enabled != Some(true) || watch_retrying_windows.is_some_and(|count| count > 0);
    let mut status = json!({
        "sensor_available": sensor.is_some(),
        "monitor_available": monitor.is_some(),
        "latest_seq": sensor.map(|metrics| metrics.latest_seq),
        "events_total": sensor.and_then(|metrics| metrics.events_total),
        "collector_available": sensor.is_some_and(|metrics| metrics.collector_available),
        "collector_long_lines_skipped_total": sensor.and_then(|metrics| metrics.collector_long_lines_skipped_total),
        "watch_enabled": watch_enabled,
        "watch_backlog": monitor.and_then(|metrics| metrics.watch_backlog),
        "watch_failures_total": monitor.and_then(|metrics| metrics.watch_failures_total),
        "watch_retrying_windows": watch_retrying_windows,
        "coverage_state": sensor.map_or("unavailable", |metrics| metrics.coverage_state(watch_degraded)),
    });
    if let Some(sensor) = sensor {
        sensor.add_source_status(&mut status);
    }
    if let Err(error) = sensor_result {
        status["sensor_error"] = json!(error);
    }
    if let Err(error) = monitor_result {
        status["monitor_error"] = json!(error);
    }
    Ok(status)
}

async fn get_metrics<T: DeserializeOwned>(
    client: &Client,
    port: Result<u16, &'static str>,
) -> Result<T, &'static str> {
    let Object(metrics): Object<T> = get(client, port?, "/metrics").await?;
    Ok(metrics)
}

fn sensor_port() -> Result<u16, &'static str> {
    local_port("BLUE_SENSOR_URL", 18081)
}

fn monitor_port() -> Result<u16, &'static str> {
    local_port("BLUE_MONITOR_URL", 18085)
}

fn local_port(name: &str, default: u16) -> Result<u16, &'static str> {
    let value = match std::env::var(name) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => return Ok(default),
        Err(std::env::VarError::NotUnicode(_)) => return Err("invalid Blue endpoint"),
    };
    let value = value.strip_suffix('/').unwrap_or(&value);
    value
        .strip_prefix(LOOPBACK)
        .filter(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|&port| port != 0)
        .ok_or("invalid Blue endpoint")
}

async fn get<T: DeserializeOwned>(
    client: &Client,
    port: u16,
    path: &str,
) -> Result<T, &'static str> {
    let mut response = client
        .get(format!("{LOOPBACK}{port}{path}"))
        .send()
        .await
        .map_err(|_| "Blue request failed")?;
    if response.status() != reqwest::StatusCode::OK {
        return Err("Blue HTTP error");
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_BODY as u64)
    {
        return Err("Blue response too large");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "Blue request failed")? {
        if chunk.len() > MAX_BODY - body.len() {
            return Err("Blue response too large");
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| SCHEMA)
}

#[derive(Deserialize)]
struct MonitorMetrics {
    watch_enabled: bool,
    watch_backlog: Option<u64>,
    watch_failures_total: Option<u64>,
    watch_retrying_windows: Option<u64>,
}

#[derive(Deserialize)]
struct SensorMetrics {
    latest_seq: u64,
    events_total: Option<u64>,
    #[serde(default)]
    collector_available: bool,
    #[serde(default)]
    collector_paused_inputs: u64,
    #[serde(default)]
    collector_dropped_records_total: u64,
    #[serde(default)]
    collector_routing_dropped_records_total: u64,
    collector_long_lines_skipped_total: Option<u64>,
    collector_start_time_seconds: Option<f64>,
    collector_sources: Option<Object<CollectorSources>>,
    #[serde(default, deserialize_with = "timestamp")]
    proxy_last_received_at: Option<DateTime<FixedOffset>>,
    #[serde(default, deserialize_with = "timestamp")]
    target_log_last_received_at: Option<DateTime<FixedOffset>>,
}

impl SensorMetrics {
    fn coverage_state(&self, watch_degraded: bool) -> &'static str {
        if !self.collector_available {
            return "unavailable";
        }
        let paused = self
            .collector_sources
            .as_ref()
            .is_some_and(|Object(sources)| {
                [&sources.proxy, &sources.target_logs]
                    .into_iter()
                    .flatten()
                    .any(|source| source.0.paused > 0)
            });
        if paused
            || watch_degraded
            || self.collector_paused_inputs > 0
            || self.collector_dropped_records_total > 0
            || self.collector_routing_dropped_records_total > 0
            || self
                .collector_long_lines_skipped_total
                .is_some_and(|count| count > 0)
        {
            "degraded"
        } else {
            "available"
        }
    }

    fn add_source_status(&self, status: &mut Value) {
        if self.collector_available
            && let Some(Object(sources)) = &self.collector_sources
            && let Some(started) = self.collector_start_time_seconds.filter(|&time| time > 0.0)
        {
            let now = Utc::now();
            let received_this_run = |received: Option<DateTime<FixedOffset>>| {
                received.is_some_and(|received| {
                    received <= now
                        && received.timestamp() as f64
                            + f64::from(received.timestamp_subsec_nanos()) / 1e9
                            >= started
                })
            };
            if let Some(Object(proxy)) = &sources.proxy {
                status["proxy_current"] = json!(
                    proxy.records_total > 0 && received_this_run(self.proxy_last_received_at)
                );
            }
            if let Some(Object(target)) = &sources.target_logs {
                status["target_logs_current"] = json!(
                    target.files_opened_total > 0
                        && target.records_total > 0
                        && received_this_run(self.target_log_last_received_at)
                );
            }
        }
    }
}

fn timestamp<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<DateTime<FixedOffset>>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|value| DateTime::parse_from_rfc3339(&value).map_err(|_| de::Error::custom(SCHEMA)))
        .transpose()
}

#[derive(Deserialize)]
struct CollectorSources {
    proxy: Option<Object<CollectorSource>>,
    target_logs: Option<Object<CollectorSource>>,
}

#[derive(Deserialize)]
struct CollectorSource {
    records_total: u64,
    #[serde(default)]
    files_opened_total: u64,
    #[serde(default)]
    paused: u64,
}

#[derive(Deserialize, Serialize)]
struct Sources {
    sources: Vec<Object<Source>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_more: Option<bool>,
}

#[derive(Deserialize, Serialize)]
struct Source {
    source: Token,
    #[serde(skip_serializing_if = "Option::is_none")]
    events_retained: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_seq: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct Incidents {
    incidents: Vec<Object<Incident>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_more: Option<bool>,
}

#[derive(Deserialize, Serialize)]
struct Incident {
    id: Token,
    #[serde(skip_serializing_if = "Option::is_none")]
    rule_id: Option<Token>,
    #[serde(skip_serializing_if = "Option::is_none")]
    event_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    severity: Option<Token>,
    #[serde(skip_serializing_if = "Option::is_none")]
    analysis_state: Option<Token>,
}

#[derive(Deserialize, Serialize)]
struct Events {
    events: Vec<Object<Event>>,
    next_after: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_more: Option<bool>,
}

#[derive(Deserialize, Serialize)]
struct Event {
    seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    event_type: Option<Token>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
}

#[derive(Serialize)]
struct Token(String);

impl<'de> Deserialize<'de> for Token {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.is_empty()
            || value.len() > 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".:_-".contains(&byte))
        {
            return Err(de::Error::custom(SCHEMA));
        }
        Ok(Self(value))
    }
}

// Derived structs also accept positional arrays. The receiver contract uses objects.
#[derive(Serialize)]
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a Blue response object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}
