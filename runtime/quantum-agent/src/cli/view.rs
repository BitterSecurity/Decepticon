//! `decepticon-cli view`: serves one engagement workspace to a local browser.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::argparse::{Argument, Kind, Parser, int};
use super::{Console, USAGE, parse_or_return, resolve};
use crate::python_file::path_text;
use crate::python_json::pretty_ascii;
use crate::reporting::viewer::launch;
use quantum_agent_harness::prelude::Fail;

const LOOPBACK: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

pub(super) static PARSER: Parser = Parser {
    prog: "decepticon-cli view",
    help: include_str!("help/view.txt"),
    arguments: &[
        Argument::positional("workspace").required(false),
        Argument::option("host", &["--host"]),
        Argument::option("port", &["--port"]).kind(Kind::Int),
        Argument::flag("no_open", &["--no-open"]),
        Argument::flag("json", &["--json"]),
    ],
    commands: None,
};

/// Serves until the process is stopped. Python prints the address and ends,
/// which also ends its server.
pub(super) async fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    let args = parse_or_return!(console, &PARSER, args);
    let workspace = match args.get("workspace").filter(|path| !path.is_empty()) {
        Some(path) => {
            let path = resolve(&expand_user(path, console))?;
            if !path.is_dir() {
                let message = format!("workspace not found: {}", path.display());
                return console.fail(message, USAGE);
            }
            path.to_string_lossy().into_owned()
        }
        None => {
            let path = console.env.get("DECEPTICON_WORKSPACE_PATH");
            path_text(path.map_or("/workspace", String::as_str))
        }
    };
    let host = args.get("host").unwrap_or(LOOPBACK[0]);
    if !LOOPBACK.contains(&host) {
        writeln!(
            console.err,
            "warning: binding beyond loopback exposes findings and steering; use an SSH tunnel instead when possible"
        )?;
    }
    let port = args.get("port").and_then(int).unwrap_or(0);
    let (server, envelope) = match launch(workspace.into(), host, port).await {
        Ok(started) => started,
        Err(Fail::Py("ValueError", refusal)) => return console.fail(refusal, USAGE),
        Err(failed) => return console.fail(failed, 1),
    };
    let field = |name: &str| envelope[name].as_str().unwrap_or_default();
    if !args.is_set("no_open") {
        open_browser(field("url"), console);
    }
    if args.is_set("json") {
        writeln!(console.out, "{}", pretty_ascii(&envelope))?;
    } else {
        writeln!(console.out, "Decepticon viewer: {}", field("url"))?;
        writeln!(console.out, "Workspace: {}", field("workspace"))?;
    }
    console.out.flush()?;
    server.await.map_err(io::Error::other)?;
    Ok(0)
}

/// Python `Path.expanduser` for the current user's home.
fn expand_user(path: &str, console: &Console<'_>) -> PathBuf {
    let rest = path.strip_prefix('~');
    let rest = rest.filter(|rest| rest.is_empty() || rest.starts_with('/'));
    match (rest, console.env.get("HOME")) {
        (Some(rest), Some(home)) => Path::new(home).join(rest.trim_start_matches('/')),
        _ => path.into(),
    }
}

/// Opens the viewer in a browser when there is a desktop. The address is
/// printed either way, so a missing browser is not an error.
fn open_browser(url: &str, console: &Console<'_>) {
    let desktop = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| console.variable(name).is_some());
    let (program, arguments): (_, &[&str]) = match std::env::consts::OS {
        "macos" => ("open", &[]),
        "windows" => ("rundll32", &["url.dll,FileProtocolHandler"]),
        _ if desktop => ("xdg-open", &[]),
        _ => return,
    };
    let browser = Command::new(program)
        .args(arguments)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    drop(browser);
}
