use std::collections::BTreeMap;
use std::io::Write as _;

use tempfile::TempPath;

use super::Error;
use super::error::wrap;
use crate::internal::platform::go::errno_text;
use crate::internal::platform::gojson::json_html_escape;

/// Writes a compose override that labels every service with its engagement, run
/// and workload. Teardown later selects containers by these labels only. The
/// file is removed when the returned path is dropped.
pub fn labeled_compose_override(
    services: &[String],
    workload: &str,
    engagement: &str,
    run_id: &str,
) -> Result<TempPath, Error> {
    let labels = BTreeMap::from([
        ("decepticon.engagement", engagement),
        ("decepticon.run", run_id),
        ("decepticon.workload", workload),
    ]);
    let services: BTreeMap<&str, _> = services
        .iter()
        .map(|service| (service.as_str(), BTreeMap::from([("labels", &labels)])))
        .collect();
    let document = serde_json::to_string(&BTreeMap::from([("services", services)]))
        .map_err(|error| wrap("encode workload labels", error))?;
    let mut file = tempfile::Builder::new()
        .prefix("decepticon-ops-labels-")
        .suffix(".json")
        .tempfile()
        .map_err(|error| wrap("create workload label override", errno_text(&error)))?;
    file.write_all(json_html_escape(&document).as_bytes())
        .map_err(|error| wrap("write workload label override", errno_text(&error)))?;
    Ok(file.into_temp_path())
}
