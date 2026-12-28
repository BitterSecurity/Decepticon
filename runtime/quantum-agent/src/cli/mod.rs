//! The `decepticon-cli` commands other than `scan`.

pub mod argparse;
mod auth;
mod blue_engagement;
pub mod python;
mod schedule;
mod transcript;
mod usage_telemetry;
mod view;
mod zip;

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use argparse::{Parsed, Parser, Stop};

use crate::api_auth;

/// The exit code of a command line that cannot be used.
pub const USAGE: u8 = 2;

const HELP: &str = include_str!("help/decepticon-cli.txt");

/// Where a command writes, and the environment variables it reads.
pub struct Console<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    pub env: HashMap<String, String>,
}

impl Console<'_> {
    /// A variable that is set and not empty.
    pub fn variable(&self, name: &str) -> Option<&str> {
        let value = self.env.get(name).map(String::as_str);
        value.filter(|value| !value.is_empty())
    }

    /// The key for the agent API at `url`, as `runtime/quantum_api_auth.py` gives
    /// it. The installation's token goes only to this machine's API.
    pub fn quantum_api_key(&self, url: &str) -> Result<Option<String>, &'static str> {
        let env = |name: &str| self.env.get(name).cloned();
        let read = |path: &str| fs::read_to_string(path).map_err(|error| error.to_string());
        if api_auth::is_local_quantum_url(url)
            && let Err(error) = api_auth::server_token_from(env, read)
        {
            return Err(if error.ends_with(" is empty") {
                "Quantum API token file is empty"
            } else {
                "Quantum API token file is unreadable"
            });
        }
        Ok(api_auth::client_token_for_url_from(url, env, read))
    }

    /// Parses `args`, or prints why it cannot and gives the exit code.
    pub fn parse(
        &mut self,
        parser: &'static Parser,
        args: &[String],
    ) -> io::Result<Result<Parsed, u8>> {
        Ok(match parser.parse(args) {
            Ok(parsed) => Ok(parsed),
            Err(Stop::Help(help)) => {
                write!(self.out, "{help}")?;
                Err(0)
            }
            Err(Stop::Usage(message)) => {
                write!(self.err, "{message}")?;
                Err(USAGE)
            }
        })
    }

    /// Writes a line as Python's `logging` does. `source` is the level, filled
    /// up to seven characters, and the name of the logger.
    pub fn log(&mut self, source: &str, message: &str) -> io::Result<()> {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
        writeln!(self.err, "{now} {source}: {message}")
    }

    /// Prints `error: {message}` and gives `code`.
    pub fn fail(&mut self, message: impl std::fmt::Display, code: u8) -> io::Result<u8> {
        writeln!(self.err, "error: {message}")?;
        Ok(code)
    }
}

/// Parses the arguments or returns from the command with an exit code.
macro_rules! parse_or_return {
    ($console:expr, $parser:expr, $args:expr) => {
        match $console.parse($parser, $args)? {
            Ok(parsed) => parsed,
            Err(code) => return Ok(code),
        }
    };
}
pub(crate) use parse_or_return;

/// Runs one command line and gives its exit code. `scan` is run by the caller,
/// which has the engagement provisioning that it shares with the MCP server.
pub async fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    let Some((command, rest)) = args.split_first() else {
        return help(console, 0);
    };
    match command.as_str() {
        "-h" | "--help" => help(console, 0),
        "zip" => zip::run(rest, console),
        "export-transcript" => transcript::run(rest, console),
        "telemetry" => usage_telemetry::run(rest, console),
        "view" => view::run(rest, console).await,
        "blue-engagement" => blue_engagement::run(rest, console),
        "auth" => auth::run(rest, console).await,
        "schedule" => schedule::run(rest, console).await,
        "time-window-resume" => {
            let message = "time-window-resume is the separate command time_window_resume";
            console.fail(message, USAGE)
        }
        unknown => {
            writeln!(console.err, "unknown subcommand: {unknown}\n")?;
            help(console, USAGE)
        }
    }
}

/// Symbolic links that one path may pass, as in Linux.
const MAX_LINKS: usize = 40;

/// Python `Path.resolve`: follows links and also accepts paths that do not
/// exist yet.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let mut resolved = std::env::current_dir()?;
    let mut links = 0;
    let mut waiting = vec![path.to_path_buf()];
    while let Some(path) = waiting.pop() {
        let mut parts = path.components();
        let Some(part) = parts.next() else {
            continue;
        };
        let rest = parts.as_path().to_path_buf();
        waiting.push(rest);
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::RootDir | Component::Prefix(_) => resolved.push(part),
            Component::Normal(name) => {
                resolved.push(name);
                if let Ok(target) = fs::read_link(&resolved) {
                    links += 1;
                    if links > MAX_LINKS {
                        return Err(io::Error::other("Symlink loop"));
                    }
                    resolved.pop();
                    waiting.push(target);
                }
            }
        }
    }
    Ok(resolved)
}

fn help(console: &mut Console<'_>, code: u8) -> io::Result<u8> {
    write!(console.err, "{HELP}")?;
    Ok(code)
}

#[cfg(test)]
mod tests;
