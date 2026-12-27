//! Lets the agent use a browser that the desktop app owns: the overlay mounts
//! the app's registration into the agent service, read-only.

use std::path::{Path, PathBuf};

use crate::internal::platform::go::Result;

#[cfg(unix)]
mod registration;
#[cfg(all(test, unix))]
mod tests;

/// Mounts one registration and the browser's socket.
#[cfg(unix)]
pub fn write_desktop_browser_overlay(
    home: &Path,
    source: &Path,
    engagement: &str,
    existing: Option<&Path>,
) -> Result<PathBuf> {
    let mounts = registration::checked(home, source, engagement)?;
    write_overlay(home, existing, &mounts)
}

/// Mounts the directory in which the desktop app publishes a registration after
/// the API has assigned a run.
#[cfg(unix)]
pub fn write_desktop_browser_registrations_overlay(
    home: &Path,
    source: &Path,
    existing: Option<&Path>,
) -> Result<PathBuf> {
    let directory = registration::checked_directory(home, source)?;
    write_overlay(
        home,
        existing,
        &[(directory, "/run/decepticon/browser-runs")],
    )
}

#[cfg(unix)]
fn write_overlay(
    home: &Path,
    existing: Option<&Path>,
    mounts: &[(PathBuf, &str)],
) -> Result<PathBuf> {
    use super::desktop_overlay;
    use crate::internal::platform::gojson::marshal;

    let mut content = desktop_overlay::base_text(existing, "services:\n  langgraph:\n")?;
    content.push_str("    volumes:\n");
    for (source, target) in mounts {
        let source = marshal(&source.to_string_lossy())?;
        content.push_str(&format!(
            "      - type: bind\n        source: {source}\n        target: {target}\n        read_only: true\n"
        ));
    }
    let file = desktop_overlay::create(home, ".desktop-browser-*.yml")?;
    desktop_overlay::finish(file, &content)
}

#[cfg(not(unix))]
const UNSUPPORTED: &str = "INCOMPATIBLE_RUNTIME: Windows browser forwarding is not qualified";

#[cfg(not(unix))]
pub fn write_desktop_browser_overlay(
    _home: &Path,
    _source: &Path,
    _engagement: &str,
    _existing: Option<&Path>,
) -> Result<PathBuf> {
    Err(UNSUPPORTED.into())
}

#[cfg(not(unix))]
pub fn write_desktop_browser_registrations_overlay(
    _home: &Path,
    _source: &Path,
    _existing: Option<&Path>,
) -> Result<PathBuf> {
    Err(UNSUPPORTED.into())
}

#[cfg(all(test, not(unix)))]
mod tests {
    use super::write_desktop_browser_overlay;

    #[test]
    fn forwarding_is_refused_without_a_trace() {
        let home = tempfile::tempdir().unwrap();
        let source = home.path().join("run").join("browser.json");
        let refused = write_desktop_browser_overlay(home.path(), &source, "fixture", None);
        let message = refused.unwrap_err().to_string();
        assert!(message.contains("Windows browser forwarding is not qualified"));
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    }
}
