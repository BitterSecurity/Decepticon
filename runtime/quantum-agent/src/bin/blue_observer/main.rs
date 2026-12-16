//! Read the local Blue service status without starting an agent.
mod blue;
mod policy;

use std::process::ExitCode;

const HELP: &str = "blue_observer status | red status
Prints filtered JSON status from the local Blue sensor and monitor.
Set BLUE_SENSOR_URL (default http://127.0.0.1:18081) and BLUE_MONITOR_URL
(default http://127.0.0.1:18085) to configure the reader. Use http://127.0.0.1:PORT.
Execution, resume and changes are disabled.";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if matches!(args.as_slice(), [s] if s == "--help" || s == "-h") {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let words = args.iter().map(|s| s.to_str()).collect::<Option<Vec<_>>>();
    let result = match words.as_deref() {
        Some(["status"]) => blue::observe(policy::Read::Status).await,
        Some(["red", "status"]) => Ok(serde_json::json!({
            "mode": "red", "execution_enabled": false, "resume_enabled": false
        })),
        _ => {
            eprintln!("Observation only. Execution and changes are disabled.");
            return 2.into();
        }
    };
    match result {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(reason) => {
            eprintln!("{reason}");
            ExitCode::FAILURE
        }
    }
}
