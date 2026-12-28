//! `decepticon-tui`: the terminal client.

use std::process::ExitCode;

use decepticon_tui::app::{App, Ending};
use decepticon_tui::env::Env;
use decepticon_tui::error::{Error, Result};
use decepticon_tui::host::Host;
use decepticon_tui::options;
use decepticon_tui::screen::Appearance;
use decepticon_tui::terminal::tty;
use decepticon_tui::ui::Level;
use decepticon_tui::utils::markdown;
use decepticon_tui::utils::run_controls::read_run_controls;

const NOT_A_TERMINAL: &str = "Raw mode is not supported on the current process.stdin, which Ink uses as input stream by default.\nRead about how to prevent this error on https://github.com/vadimdemedes/ink/#israwmodesupported";

fn run(env: Env, args: &[String]) -> Result<Ending> {
    let failed = |error: std::io::Error| Error::new(error.to_string());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(failed)?;
    let (input, output) = tty::is_terminal();
    if !input {
        return Err(Error::new(NOT_A_TERMINAL));
    }
    let appearance = Appearance {
        level: Level::detect(&env, args, output),
        markdown: markdown::Options::detect(&env, args, output),
    };
    let host = Host::new(env)?;
    let client = async {
        let app = App::open(host, appearance)?;
        app.run().await
    };
    tokio::task::LocalSet::new()
        .block_on(&runtime, client)
        .map_err(failed)
}

fn main() -> ExitCode {
    let env = Env::from_process();
    if let Err(error) = read_run_controls(&env) {
        eprintln!("{}", error.message);
        return ExitCode::FAILURE;
    }
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    options::apply(&args, &env);
    match run(env, &args) {
        Ok(Ending::Code(code)) => ExitCode::from(code),
        Ok(Ending::Signal(signal)) => match tty::die(signal) {
            Ok(()) => ExitCode::FAILURE,
            Err(error) => fail(&error.to_string()),
        },
        Err(error) => fail(&error.message),
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("\nDecepticon CLI error: {message}");
    ExitCode::FAILURE
}
