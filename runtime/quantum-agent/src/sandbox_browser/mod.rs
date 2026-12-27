//! The browser runner inside the sandbox. `crate::browser` is its caller.
//!
//! Each run performs one action and prints one JSON object. Which hosts the
//! browser may reach is decided by the sandbox's network policy, not here.

mod actions;
mod contract;
mod obscura;

use std::io::Read;
use std::path::PathBuf;

use crate::python_value::python_repr_str as str_repr;
use crate::sandbox_server::decode_base64_lenient;
use crate::sandbox_server::files::{realpath, within};
use crate::sandbox_server::workspace::WORKSPACE_ROOT;
use contract::{MAX_REQUEST_BYTES, Outcome, Request, failure};
use obscura::Obscura;

const PROVIDER: &str = "obscura";
const USAGE: &str = "usage: sandbox_browser call --workspace W [--provider P] (--request-b64 B | --request-stdin)\n       sandbox_browser shutdown --workspace W [--provider P]\n       sandbox_browser providers";

/// Why a run ended without a result object.
#[derive(Debug, PartialEq)]
pub enum RunError {
    /// Wrong arguments; exit status 2.
    Usage(String),
    /// A fault that Python shows as a traceback; exit status 1.
    Crash(String),
}

/// How an action failed.
#[derive(Debug, PartialEq)]
enum Fault {
    /// A failure with an error code for the caller.
    Coded(&'static str, String),
    Crash(String),
}

enum Source {
    Encoded(String),
    Stdin,
}

struct Options {
    workspace: String,
    provider: String,
    /// `None` for `shutdown`.
    source: Option<Source>,
}

fn usage(message: impl std::fmt::Display) -> RunError {
    RunError::Usage(format!("{USAGE}\nerror: {message}"))
}

impl Options {
    fn parse(command: &str, args: &[String]) -> Result<Self, RunError> {
        let call = match command {
            "call" => true,
            "shutdown" => false,
            _ => return Err(usage(format!("invalid choice: {}", str_repr(command)))),
        };
        let (mut workspace, mut provider, mut source) = (None, PROVIDER.to_owned(), None);
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            if name == "--request-stdin" && call && inline.is_none() {
                set_source(&mut source, Source::Stdin)?;
                continue;
            }
            let known =
                matches!(name, "--workspace" | "--provider") || (call && name == "--request-b64");
            if !known {
                return Err(usage(format!("unrecognized arguments: {arg}")));
            }
            let value = inline
                .or_else(|| args.next().filter(|next| !next.starts_with('-')).cloned())
                .ok_or_else(|| usage(format!("argument {name}: expected one argument")))?;
            match name {
                "--workspace" => workspace = Some(value),
                "--provider" => provider = value,
                _ => set_source(&mut source, Source::Encoded(value))?,
            }
        }
        if call && source.is_none() {
            return Err(usage(
                "one of the arguments --request-b64 --request-stdin is required",
            ));
        }
        Ok(Self {
            workspace: workspace
                .ok_or_else(|| usage("the following arguments are required: --workspace"))?,
            provider,
            source,
        })
    }
}

fn set_source(source: &mut Option<Source>, value: Source) -> Result<(), RunError> {
    match source.replace(value) {
        None => Ok(()),
        Some(_) => Err(usage("only one request source is allowed")),
    }
}

/// Resolves links and refuses a workspace outside `/workspace`.
fn resolve_workspace(raw: &str) -> Result<PathBuf, Fault> {
    use std::os::unix::ffi::OsStringExt;
    let path = realpath(raw.as_bytes())
        .ok_or_else(|| Fault::Crash("workspace path cannot be resolved".into()))?;
    if within(&path, WORKSPACE_ROOT.as_bytes()) {
        return Ok(std::ffi::OsString::from_vec(path).into());
    }
    Err(invalid_request(
        "workspace must be /workspace or a directory under it",
    ))
}

fn invalid_request(message: impl Into<String>) -> Fault {
    Fault::Coded("invalid_request", message.into())
}

fn read_request(source: Source, stdin: impl Read) -> Result<Request, Fault> {
    let raw = match source {
        Source::Stdin => {
            let mut raw = Vec::new();
            stdin
                .take(MAX_REQUEST_BYTES as u64 + 1)
                .read_to_end(&mut raw)
                .map_err(|error| Fault::Crash(error.to_string()))?;
            raw
        }
        Source::Encoded(text) => {
            let text = text.replace('-', "+").replace('_', "/");
            decode_base64_lenient(&text)
                .ok_or_else(|| invalid_request("request is not base64url: Incorrect padding"))?
        }
    };
    Request::parse(&raw)
}

/// Runs the action; `action` keeps its name for the failure report.
async fn perform(
    options: Options,
    stdin: impl Read,
    action: &mut String,
) -> Result<Outcome, Fault> {
    let workspace = resolve_workspace(&options.workspace)?;
    if options.provider != PROVIDER {
        return Err(Fault::Coded(
            "provider_unavailable",
            format!(
                "unknown browser provider {}; available: {PROVIDER}",
                str_repr(&options.provider)
            ),
        ));
    }
    let mut browser = Obscura::new(&workspace);
    let Some(source) = options.source else {
        browser.shutdown().await?;
        return Ok(Outcome::default());
    };
    let request = read_request(source, stdin)?;
    action.clone_from(&request.action);
    browser.invoke(&request).await
}

/// Runs one command: the line to print and whether it succeeded.
pub async fn run(args: &[String], stdin: impl Read) -> Result<(String, bool), RunError> {
    let (command, rest) = args
        .split_first()
        .ok_or_else(|| usage("the following arguments are required: command"))?;
    if command == "providers" && rest.is_empty() {
        let line = format!(r#"{{"ok": true, "providers": ["{PROVIDER}"]}}"#);
        return Ok((line, true));
    }
    let options = Options::parse(command, rest)?;
    let provider = options.provider.clone();
    let mut action = "shutdown".to_owned();
    match perform(options, stdin, &mut action).await {
        Ok(outcome) => Ok((outcome.to_json(&action, &provider), true)),
        Err(Fault::Coded(code, message)) => {
            Ok((failure(&action, &provider, code, &message), false))
        }
        Err(Fault::Crash(message)) => Err(RunError::Crash(message)),
    }
}

#[cfg(test)]
mod tests;
