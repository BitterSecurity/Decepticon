//! HTTP queries to the sensor and monitor.

use std::time::Duration;

use crate::error::Result;
use crate::host::Host;
use crate::http::Request;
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
