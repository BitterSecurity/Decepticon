//! Runs Ghidra's `analyzeHeadless` on this host with a postScript that writes
//! JSON to a file.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use serde_json::{Value, json};
use tokio::process::Command;

use super::ghidra::Config;
use crate::python_json::{loads, prefix};
use crate::python_text::{ReadError, decode_utf8, path_text, read_text, universal_newlines};
use crate::python_tool::{os_error, python_error};

const LAUNCHER: &str = "analyzeHeadless";

/// A directory only this user can open, removed when dropped.
struct PrivateDirectory(PathBuf);

impl PrivateDirectory {
    fn create() -> std::io::Result<Self> {
        let name = format!("dcp_ghidra_{}", uuid::Uuid::new_v4().simple());
        let path = std::env::temp_dir().join(name);
        create_private(&path)?;
        Ok(Self(path))
    }
}

impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("Ghidra work directory {} stays: {error}", self.0.display());
        }
    }
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir(path)
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use rustix::fs::{Access, access};
    path.is_file() && access(path, Access::EXEC_OK).is_ok()
}

#[cfg(not(unix))]
fn executable(path: &Path) -> bool {
    path.is_file()
}

/// The launcher in the install directory, or else on `PATH`.
pub(super) fn find_analyze_headless(install_dir: &str) -> Option<String> {
    let installed = ["support/", ""]
        .iter()
        .flat_map(|folder| ["", ".bat"].map(|suffix| format!("{folder}{LAUNCHER}{suffix}")))
        .map(|name| path_text(&format!("{install_dir}/{name}")))
        .find(|path| Path::new(path).exists());
    installed.or_else(|| {
        let search = std::env::var_os("PATH")?;
        std::env::split_paths(&search)
            .map(|folder| folder.join(LAUNCHER))
            .find(|path| executable(path))
            .map(|path| path.to_string_lossy().into_owned())
    })
}

fn tail(text: &str, count: usize) -> String {
    let skipped = text.chars().count().saturating_sub(count);
    text.chars().skip(skipped).collect()
}

/// Python's `returncode`: a signal shows as its negative number.
fn return_code(output: &Output) -> i32 {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&output.status);
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    signal.map_or_else(|| output.status.code().unwrap_or(-1), |signal| -signal)
}

/// Imports `binary` into a throwaway project, runs `script` over it and returns
/// the JSON it wrote, or an object with an `error`.
pub(super) async fn run_headless(
    config: &Config,
    binary: &str,
    script: &str,
    script_args: &[&str],
) -> Result<Value, Fail> {
    let Some(launcher) = find_analyze_headless(&config.install_dir) else {
        return Ok(json!({"error": format!(
            "analyzeHeadless not found. Set GHIDRA_INSTALL_DIR (tried {})",
            config.install_dir
        )}));
    };
    let directory = PrivateDirectory::create().map_err(os_error)?;
    let script_path = directory.0.join("dcp_script.py");
    let project = directory.0.join("project");
    let out_path = directory.0.join("dcp_out.json");
    std::fs::write(&script_path, script).map_err(os_error)?;
    std::fs::create_dir(&project).map_err(os_error)?;
    let mut command = Command::new(&launcher);
    command
        .arg(&project)
        .args(["dcp_tmp", "-import", binary, "-postScript"])
        .arg(&script_path)
        .args(script_args)
        .arg("-deleteProject")
        .env("DCP_GHIDRA_OUT", &out_path)
        .current_dir(&directory.0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let limit = Duration::from_secs(config.headless_timeout);
    let output = match tokio::time::timeout(limit, command.output()).await {
        Err(_) => {
            return Ok(json!({"error": format!(
                "Ghidra headless timed out after {}s", config.headless_timeout
            )}));
        }
        Ok(Err(error)) => return launch_error(&error, &launcher),
        Ok(Ok(output)) => output,
    };
    collect_result(output, &out_path)
}

fn launch_error(error: &std::io::Error, launcher: &str) -> Result<Value, Fail> {
    match error.kind() {
        std::io::ErrorKind::NotFound => {
            Ok(json!({"error": format!("analyzeHeadless not executable: {launcher}")}))
        }
        std::io::ErrorKind::PermissionDenied => {
            Err(python_error("PermissionError", error.to_string()))
        }
        _ => match ReadError::new(error, launcher) {
            ReadError::Os(message) => Err(python_error("OSError", message)),
            ReadError::Other(fail) => Err(fail),
        },
    }
}

fn collect_result(output: Output, out_path: &Path) -> Result<Value, Fail> {
    let code = return_code(&output);
    let stdout = universal_newlines(decode_utf8(output.stdout)?);
    let stderr = universal_newlines(decode_utf8(output.stderr)?);
    if !out_path.exists() {
        // analyzeHeadless exits 0 even when its script fails, so the missing
        // file is the sign of failure.
        return Ok(json!({
            "error": format!("Ghidra headless produced no output file (exit code {code})"),
            "stderr_tail": tail(&stderr, 2000),
            "stdout_tail": tail(&stdout, 1000),
        }));
    }
    let raw = match read_text(&out_path.to_string_lossy()) {
        Ok(raw) => raw,
        Err(ReadError::Os(message)) => return Err(python_error("OSError", message)),
        Err(ReadError::Other(fail)) => return Err(fail),
    };
    match loads(&raw) {
        Ok(value) => Ok(value),
        Err(error) if error.is_decode_error() => Ok(json!({
            "error": format!("JSON parse error in Ghidra output: {error}"),
            "raw": prefix(&Value::String(raw), 2000)?,
        })),
        Err(error) => Err(error.into()),
    }
}
