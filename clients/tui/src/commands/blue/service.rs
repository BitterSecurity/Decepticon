//! HTTP queries to the sensor and monitor.

use std::time::Duration;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::host::Host;
use crate::http::{Redirect, Request};
use crate::signal::AbortSignal;

const TIMEOUT: Duration = Duration::from_secs(5);

pub fn sensor_url(host: &Host) -> String {
    host.env
        .get("BLUE_SENSOR_URL")
        .unwrap_or_else(|| "http://127.0.0.1:18081".into())
}

pub fn monitor_url(host: &Host) -> String {
    host.env
        .get("BLUE_MONITOR_URL")
        .unwrap_or_else(|| "http://127.0.0.1:18085".into())
}

/// Whether both services answer their metrics endpoint.
pub async fn blue_monitor_ready(host: &Host) -> bool {
    let probe = async |url: String| -> Result<bool> {
        let request = Request::get(format!("{url}/metrics"));
        Ok(host
            .http
            .fetch(request, &AbortSignal::timeout(TIMEOUT))
            .await?
            .ok())
    };
    futures::try_join!(probe(monitor_url(host)), probe(sensor_url(host)))
        .is_ok_and(|(monitor, sensor)| monitor && sensor)
}

async fn query(host: &Host, url: String, service: &str) -> Result<Value> {
    let request = Request::get(url).redirect(Redirect::Error);
    let response = host
        .http
        .fetch(request, &AbortSignal::timeout(TIMEOUT))
        .await?;
    if !response.ok() {
        return Err(Error::new(format!(
            "Blue {service} HTTP {}",
            response.status()
        )));
    }
    response.json().await
}

pub async fn query_sensor(host: &Host, path: &str) -> Result<Value> {
    query(host, format!("{}{path}", sensor_url(host)), "receiver").await
}

pub async fn query_monitor(host: &Host, path: &str) -> Result<Value> {
    query(host, format!("{}{path}", monitor_url(host)), "monitor").await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorState {
    pub connected: bool,
    /// `None` when the sensor does not say.
    pub collector_ready: Option<bool>,
}

impl std::fmt::Display for SensorState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        let sensor = if self.connected {
            "connected"
        } else {
            "unavailable"
        };
        let collector = match self.collector_ready {
            Some(true) => "ready",
            Some(false) => "unavailable",
            None => "unknown",
        };
        write!(formatter, "Sensor: {sensor} · Collector: {collector}")
    }
}

/// Any failure or malformed answer counts as an unavailable sensor.
pub async fn read_sensor_state(host: &Host) -> SensorState {
    let metrics = query_sensor(host, "/metrics").await.unwrap_or_default();
    let latest = metrics["latest_seq"].as_f64();
    let connected = latest.is_some_and(|latest| {
        latest.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&latest)
    });
    let collector_ready = metrics["collector_available"]
        .as_bool()
        .filter(|_| connected);
    SensorState {
        connected,
        collector_ready,
    }
}
