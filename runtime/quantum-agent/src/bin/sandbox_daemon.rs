//! The daemon inside the sandbox image, its managed startup and its bridge.

#[cfg(target_os = "linux")]
use decepticon_quantum_runtime::sandbox_server::{
    Config, bridge, managed_config, serve, start_managed,
};

#[cfg(target_os = "linux")]
const USAGE: &str = "Usage: sandbox_daemon [serve | managed-start | managed-serve | bridge]\n\
     serve          serve on SANDBOX_DAEMON_HOST:SANDBOX_DAEMON_PORT (default)\n\
     managed-start  read the approved scope from stdin and start the daemon\n\
     managed-serve  serve on 127.0.0.1:9999 for managed-start\n\
     bridge         send one request from stdin to the local daemon";

#[cfg(target_os = "linux")]
async fn run(command: &str) -> Result<(), String> {
    match command {
        "serve" => serve(Config::from_env()?).await,
        "managed-serve" => serve(managed_config()?).await,
        "managed-start" => start_managed(std::io::stdin()).map(|line| println!("{line}")),
        "bridge" => bridge(std::io::stdin().lock())
            .await
            .map(|line| println!("{line}")),
        _ => Err(USAGE.into()),
    }
}

#[cfg(target_os = "linux")]
#[tokio::main]
async fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let command = match args.as_slice() {
        [] => "serve",
        [command] => command,
        _ => "",
    };
    match run(command).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("The sandbox daemon runs on Linux only.");
    std::process::ExitCode::FAILURE
}
