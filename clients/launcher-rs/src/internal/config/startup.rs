use crate::internal::platform::go;

/// The Compose startup budget in seconds. The launcher and its opscontrol
/// daemon must normalize it alike, or they see each other's configuration as
/// changed.
pub fn startup_timeout_seconds() -> String {
    match go::getenv("DECEPTICON_STARTUP_TIMEOUT_SECONDS").parse::<i64>() {
        Ok(seconds) if seconds > 0 => seconds.to_string(),
        _ => "600".to_string(),
    }
}
