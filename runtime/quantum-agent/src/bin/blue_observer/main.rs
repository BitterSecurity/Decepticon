//! Read the local Blue services without starting an agent.
mod blue;
mod policy;
mod server;

use std::process::ExitCode;

const HELP: &str = "blue_observer status | sources [LIMIT] | incidents [LIMIT] | events [AFTER [LIMIT]] | red status
blue_observer serve [--port PORT]
Prints filtered JSON from the local Blue sensor and monitor. LIMIT is 1 to 100, default 20.
The event cursor starts at zero. Use the returned next_after for the next page.
Serve starts the read-only HTTP API on 127.0.0.1 and prints its URL.
Omit --port or use --port 0 to let the OS choose a port.
Set BLUE_SENSOR_URL (default http://127.0.0.1:18081) and BLUE_MONITOR_URL
(default http://127.0.0.1:18085) to configure the reader. Use http://127.0.0.1:PORT.
Execution and resume are disabled.";

fn command(args: &[&str]) -> Option<policy::Allowed> {
    let read = |path, query| policy::authorize("GET", path, query);
    let digits = |s: &str| s.bytes().all(|c| c.is_ascii_digit());
    match args {
        ["red", "status"] => read("/red/status", None),
        ["status"] => read("/blue/status", None),
        ["sources"] => read("/blue/sources", None),
        ["incidents"] => read("/blue/incidents", None),
        ["events"] => read("/blue/events", None),
        ["sources", n] if digits(n) => read("/blue/sources", Some(&format!("limit={n}"))),
        ["incidents", n] if digits(n) => read("/blue/incidents", Some(&format!("limit={n}"))),
        ["events", after] if digits(after) => read("/blue/events", Some(&format!("after={after}"))),
        ["events", after, n] if digits(after) && digits(n) => {
            read("/blue/events", Some(&format!("after={after}&limit={n}")))
        }
        _ => None,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if matches!(args.as_slice(), [s] if s == "--help" || s == "-h") {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let words = args.iter().map(|s| s.to_str()).collect::<Option<Vec<_>>>();
    let result = match words.as_deref() {
        Some(["serve"]) => server::serve(0).await,
        Some(["serve", "--port", value]) => match value.parse::<u16>() {
            Ok(port) if value.bytes().all(|byte| byte.is_ascii_digit()) => {
                server::serve(port).await
            }
            _ => {
                eprintln!("Invalid loopback port");
                return 2.into();
            }
        },
        words => {
            let Some(request) = words.and_then(command) else {
                eprintln!("{}", policy::DENIED);
                return 2.into();
            };
            policy::report(request)
                .await
                .map(|report| println!("{report}"))
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("{reason}");
            ExitCode::FAILURE
        }
    }
}
