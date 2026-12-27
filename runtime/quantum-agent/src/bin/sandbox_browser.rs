//! The browser runner inside the sandbox image.

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use decepticon_quantum_runtime::sandbox_browser::{RunError, run};
    let args: Vec<_> = std::env::args().skip(1).collect();
    match run(&args, std::io::stdin().lock()).await {
        Ok((line, ok)) => {
            println!("{line}");
            std::process::ExitCode::from(u8::from(!ok))
        }
        Err(RunError::Usage(message)) => {
            eprintln!("{message}");
            std::process::ExitCode::from(2)
        }
        Err(RunError::Crash(message)) => {
            eprintln!("{message}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("The sandbox browser runner runs on Linux only.");
    std::process::ExitCode::FAILURE
}
