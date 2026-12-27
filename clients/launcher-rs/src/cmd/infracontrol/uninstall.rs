use crate::internal::infracontrol::detect_service_manager;
use crate::internal::platform::go::Error;
use crate::internal::ui;

pub fn run() -> Result<(), Error> {
    let manager = detect_service_manager();
    if !manager.available() {
        ui::info("No supported service manager on this host; nothing to uninstall.");
        return Ok(());
    }
    if !manager.installed()? {
        ui::info("infracontrol service is not installed; nothing to do.");
        return Ok(());
    }
    manager.uninstall()?;
    ui::success(
        "infracontrol service removed. Future `decepticon start` will use the launcher-spawn \
         fallback unless reinstalled.",
    );
    Ok(())
}
