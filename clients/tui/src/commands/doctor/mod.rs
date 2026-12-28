//! `/doctor`: the read-only session diagnostics.

mod report;
mod session;

pub use report::{DoctorReport, format_doctor_report};
pub use session::{PluginResolution, SessionDoctor, read_session_doctor};
