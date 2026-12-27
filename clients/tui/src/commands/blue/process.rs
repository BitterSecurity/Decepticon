//! Runs Docker and the engagement CLI.

use std::process::Stdio;

use tokio::process::Command;

use crate::error::{Error, Result};
use crate::http;

pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// Node's exit code: `null` after a signal.
    pub fn code_text(&self) -> String {
        self.code
            .map_or_else(|| "null".into(), |code| code.to_string())
    }
}

/// Run a program with exactly the given environment and collect its output.
pub async fn run(
    program: &str,
    args: &[String],
    environment: &[(String, String)],
) -> Result<Output> {
    let output = Command::new(program)
        .args(args)
        .env_clear()
        .envs(environment.iter().cloned())
        .stdin(Stdio::null())
        .kill_on_drop(false)
        .output()
        .await
        .map_err(|error| spawn_error(program, &error))?;
    Ok(Output {
        code: output.status.code(),
        stdout: http::decode(&output.stdout),
        stderr: http::decode(&output.stderr),
    })
}

/// Node reports `spawn docker ENOENT`.
fn spawn_error(program: &str, error: &std::io::Error) -> Error {
    let mut failure = Error::io(error, "spawn", "");
    let code = failure
        .message
        .split(':')
        .next()
        .unwrap_or_default()
        .to_owned();
    failure.message = format!("spawn {program} {code}");
    failure
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn passes_exactly_the_given_environment() {
        let environment = [("ONLY".to_owned(), "this".to_owned())];
        let output = run("/usr/bin/env", &[], &environment).await.expect("run");
        assert_eq!(
            (output.stdout.as_str(), output.code_text().as_str()),
            ("ONLY=this\n", "0")
        );
    }

    #[tokio::test]
    async fn names_a_missing_program_like_node() {
        let failure = run("/nowhere/docker", &[], &[]).await.err().expect("error");
        assert_eq!(failure.message, "spawn /nowhere/docker ENOENT");
    }
}
