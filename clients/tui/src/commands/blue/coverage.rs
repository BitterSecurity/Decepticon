//! Reports what the collector has delivered.

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone};
use serde_json::Value;

use super::launch::{run_compose, run_docker};
use super::service::{query_monitor, query_sensor};
use crate::error::{Error, Result};
use crate::host::Host;
use crate::js;

/// `${value ?? fallback}`.
fn or(value: &Value, fallback: &str) -> String {
    if value.is_null() {
        fallback.into()
    } else {
        js::string(value)
    }
}

/// The host directory mounted into the running collector.
pub async fn enrolled_log_source(host: &Host) -> Result<String> {
    let id = run_compose(
        host,
        &["ps", "-q", "blue-collector"],
        host.env.pairs(),
        false,
    )
    .await?;
    let id = js::trim(&id);
    if id.is_empty() {
        return Ok("collector not running".into());
    }
    let inspect = ["inspect", "--format", "{{json .Mounts}}", id]
        .map(String::from)
        .to_vec();
    let mounts =
        js::parse(&run_docker(inspect, &host.env.pairs()).await?).map_err(Error::syntax)?;
    let mounts = mounts
        .as_array()
        .ok_or_else(|| Error::type_error("mounts.find is not a function"))?;
    let mount = mounts
        .iter()
        .find(|mount| mount["Destination"] == "/target-logs");
    Ok(match mount {
        Some(mount) if mount["Type"] == "bind" => or(&mount["Source"], "unknown"),
        _ => "none (proxy only)".into(),
    })
}

/// `Date.parse` for the ISO forms the receiver writes.
fn parse_time(text: &str) -> Option<i64> {
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return Some(time.timestamp_millis());
    }
    if let Ok(time) = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f") {
        return Local
            .from_local_datetime(&time)
            .earliest()
            .map(|time| time.timestamp_millis());
    }
    let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    Some(date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis())
}

fn received_during_run(received: &Value, started: &Value) -> bool {
    let started = started.as_f64().filter(|started| *started != 0.0);
    let received = received.as_str().and_then(parse_time);
    started
        .zip(received)
        .is_some_and(|(started, received)| received as f64 >= started * 1000.0)
}

fn is_zero(value: &Value) -> bool {
    value.as_f64() == Some(0.0)
}

/// Whether each source has delivered a record during this collector run.
pub fn assess_blue_coverage(log_source: &str, metrics: &Value) -> Vec<String> {
    if !js::truthy(&metrics["collector_available"]) {
        return vec!["Collector is unavailable; source delivery cannot be verified.".into()];
    }
    let sources = &metrics["collector_sources"];
    let since = &metrics["collector_start_time_seconds"];
    let proxied = sources["proxy"]["records_total"]
        .as_f64()
        .is_some_and(|count| count > 0.0)
        && received_during_run(&metrics["proxy_last_received_at"], since);
    let proxy = if proxied {
        "Proxy: an HTTP record reached the receiver during this collector run."
    } else {
        "Proxy: no HTTP record confirmed during this collector run; send a request through http://127.0.0.1:18080."
    };
    let target = &sources["target_logs"];
    let logs = match log_source {
        "none (proxy only)" => "Target logs: no host log directory enrolled.".into(),
        "collector not running" => "Target logs: collector is not running.".into(),
        source if !js::truthy(target) || is_zero(&target["files_opened_total"]) => {
            format!("Target logs: {source} is mounted, but no matching top-level file has been opened.")
        }
        _ if is_zero(&target["records_total"])
            || !received_during_run(&metrics["target_log_last_received_at"], since) =>
        {
            "Target logs: a file was opened, but no record reached the receiver during this collector run.".into()
        }
        _ => "Target logs: a record reached the receiver during this collector run. Produce a new target log to confirm live emission.".into(),
    };
    vec![proxy.into(), logs]
}

async fn watch_line(host: &Host) -> Result<String> {
    let metrics = query_monitor(host, "/metrics").await?;
    let state = if js::truthy(&metrics["watch_enabled"]) {
        "running"
    } else {
        "disabled"
    };
    let show = |name: &str| or(&metrics[name], "undefined");
    Ok(format!(
        "\nAI watch: {state}; backlog={}; retrying={}; failed_windows={}",
        show("watch_backlog"),
        show("watch_retrying_windows"),
        show("watch_failures_total")
    ))
}

/// Name, metric and what an absent value is shown as.
fn counters(metrics: &Value) -> [(&'static str, String); 14] {
    let target = &metrics["collector_sources"]["target_logs"];
    [
        (
            "log_files_opened",
            or(&target["files_opened_total"], "unknown"),
        ),
        (
            "log_records_collected",
            or(&target["records_total"], "unknown"),
        ),
        ("target_log_events", or(&metrics["target_log_events"], "0")),
        (
            "last_target_log",
            or(&metrics["target_log_last_received_at"], "never"),
        ),
        ("proxy_events", or(&metrics["proxy_events"], "0")),
        (
            "last_proxy_event",
            or(&metrics["proxy_last_received_at"], "never"),
        ),
        (
            "events_ingested",
            or(&metrics["events_ingested_total"], "unknown"),
        ),
        (
            "events_evicted",
            or(&metrics["events_evicted_total"], "undefined"),
        ),
        (
            "long_lines_skipped",
            or(&metrics["collector_long_lines_skipped_total"], "0"),
        ),
        (
            "output_dropped",
            or(&metrics["collector_dropped_records_total"], "0"),
        ),
        (
            "routing_dropped",
            or(&metrics["collector_routing_dropped_records_total"], "0"),
        ),
        (
            "retry_failures",
            or(&metrics["collector_retries_failed_total"], "0"),
        ),
        ("rejected", or(&metrics["rejected_total"], "undefined")),
        (
            "paused_inputs",
            or(&metrics["collector_paused_inputs"], "0"),
        ),
    ]
}

async fn coverage_line(host: &Host) -> Result<String> {
    let (source, metrics) =
        futures::try_join!(enrolled_log_source(host), query_sensor(host, "/metrics"))?;
    let collector = if js::truthy(&metrics["collector_available"]) {
        "ready"
    } else {
        "unavailable"
    };
    let fields: Vec<String> = counters(&metrics)
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    Ok(format!(
        "\nCoverage: logs={source}; collector={collector}; {}",
        fields.join("; ")
    ))
}

/// `/blue status`: containers, the AI watch and coverage; the last two degrade.
pub async fn status(host: &Host) -> Result<String> {
    let output = run_compose(host, &["ps"], host.env.pairs(), false).await?;
    let containers = match js::trim(&output) {
        "" => "Blue sensor is not running. Use /blue up 127.0.0.1:3000.",
        containers => containers,
    };
    let watch = watch_line(host)
        .await
        .unwrap_or_else(|_| "\nAI watch: unavailable".into());
    let coverage = coverage_line(host)
        .await
        .unwrap_or_else(|_| "\nCoverage: sensor or source unavailable".into());
    Ok(format!("{containers}{watch}{coverage}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn metrics() -> Value {
        json!({
            "collector_available": true, "collector_start_time_seconds": 1000,
            "proxy_last_received_at": "1970-01-01T00:16:41.000Z",
            "target_log_last_received_at": "1970-01-01T00:16:42.000Z",
            "collector_sources": {
                "proxy": { "records_total": 1, "files_opened_total": 1 },
                "target_logs": { "records_total": 1, "files_opened_total": 1 },
            },
        })
    }

    #[test]
    fn distinguishes_current_old_missing_and_silent_sources() {
        let lines = assess_blue_coverage("/srv/logs", &metrics());
        assert!(
            lines[0].contains("HTTP record reached")
                && lines[1].contains("record reached the receiver")
        );
        let assess = |pointer: &str, value: Value| {
            let mut metrics = metrics();
            *metrics.pointer_mut(pointer).expect("field") = value;
            assess_blue_coverage("/srv/logs", &metrics)
        };
        let old = assess(
            "/target_log_last_received_at",
            json!("1970-01-01T00:16:39.000Z"),
        );
        assert!(old[1].contains("no record reached"));
        let missing = assess(
            "/collector_sources/target_logs/files_opened_total",
            json!(0),
        );
        assert!(missing[1].contains("no matching top-level file"));
        let silent = assess("/collector_sources/target_logs/records_total", json!(0));
        assert!(silent[1].contains("no record reached"));
        assert!(
            assess("/proxy_last_received_at", Value::Null)[0].contains("no HTTP record confirmed")
        );
        assert_eq!(assess("/collector_available", json!(false)).len(), 1);
        assert!(
            assess_blue_coverage("none (proxy only)", &metrics())[1]
                .contains("no host log directory")
        );
        assert!(
            assess_blue_coverage("collector not running", &metrics())[1]
                .contains("collector is not running")
        );
    }
}
