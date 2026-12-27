use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::internal::infracontrol::{
    daemon_get, detect_service_manager, host_socket_path, service_unit_name,
};
use crate::internal::platform::go::Error;
use crate::internal::platform::gojson::json_html_escape;
use crate::internal::ui;

const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);

pub fn run() -> Result<(), Error> {
    let manager = detect_service_manager();
    ui::info(&format!("Service manager: {}", manager.name()));
    if manager.available() {
        ui::info(&format!(
            "  unit={}  installed={}  active={}",
            service_unit_name(),
            manager.installed()?,
            manager.active()
        ));
    }
    match probe_health(&host_socket_path()) {
        Err(error) => ui::warning(&format!("Daemon socket: {error}")),
        Ok(health) => {
            ui::success("Daemon /v1/health:");
            ui::print_raw(&format!("{health}\n"));
        }
    }
    Ok(())
}

/// Asks the daemon for its health and returns the envelope as indented JSON.
pub(super) fn probe_health(socket_path: &Path) -> Result<String, Error> {
    let (status, body) = daemon_get(socket_path, "/v1/health", HEALTH_TIMEOUT)
        .map_err(|error| Error::new(format!("not reachable ({error})")))?;
    if status != 200 {
        return Err(Error::new(format!("unexpected status {status}")));
    }
    let health: BTreeMap<String, Value> =
        serde_json::from_slice(&body).map_err(|error| Error::new(error.to_string()))?;
    let text =
        serde_json::to_string_pretty(&health).map_err(|error| Error::new(error.to_string()))?;
    Ok(format!(
        "  {}",
        json_html_escape(&text).replace('\n', "\n  ")
    ))
}
