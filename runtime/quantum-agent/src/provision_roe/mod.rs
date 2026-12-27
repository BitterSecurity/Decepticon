//! Installs the rules of engagement that an operator reviewed into an existing
//! engagement. An installed document is never replaced.

mod document;

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::click::Command;
use crate::python_file::path_text;
use crate::reporting::export::os_error;

const HELP: &str = "
 Usage: provision_roe [OPTIONS]

 Create-only import: the installed scope is what the middleware enforces.

╭─ Options ────────────────────────────────────────────────────────────────────╮
│ --workspace                    PATH  Existing engagement directory.          │
│ --file                         PATH  Operator-reviewed RoE JSON file.        │
│ --confirm      --no-confirm          Attest that you are authorized to       │
│                                      provision this RoE.                     │
│                                      [default: no-confirm]                   │
│ --schema       --no-schema           Print the canonical planning RoE JSON   │
│                                      Schema.                                 │
│                                      [default: no-schema]                    │
│ --help                               Show this message and exit.             │
╰──────────────────────────────────────────────────────────────────────────────╯

";

const SCHEMA: &str = include_str!("schema.json");

const COMMAND: Command = Command {
    name: "provision_roe",
    typer: true,
    values: &["--workspace", "--file"],
    switches: &["--confirm", "--schema"],
};

/// Runs one command line and gives its exit code.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    match answer(args) {
        Ok(text) => {
            write!(out, "{text}")?;
            Ok(0)
        }
        Err(message) => {
            write!(err, "{}", COMMAND.usage(&message))?;
            Ok(2)
        }
    }
}

fn answer(args: &[String]) -> Result<String, String> {
    let given = COMMAND.parse(args)?;
    if given.help {
        return Ok(HELP.into());
    }
    if given.is_on("--schema") {
        return Ok(SCHEMA.into());
    }
    let (workspace, file) = (given.value("--workspace"), given.value("--file"));
    let (Some(workspace), Some(file), true) = (workspace, file, given.is_on("--confirm")) else {
        return Err(
            "Invalid value: Provide --workspace, --file, and explicit operator --confirm.".into(),
        );
    };
    let destination = format!("{}/plan/roe.json", path_text(workspace));
    let destination = path_text(&destination);
    install(Path::new(workspace), Path::new(file))
        .map_err(|message| format!("Invalid value: {message}"))?;
    Ok(format!(
        "Provisioned {destination}. The middleware enforces this scope.\n"
    ))
}

fn install(workspace: &Path, file: &Path) -> Result<(), String> {
    let payload = fs::read(file).map_err(|error| os_error(file, error).message)?;
    document::check(&payload)?;
    let plan = workspace.join("plan");
    if !workspace.is_dir() || !plan.is_dir() || plan.is_symlink() {
        return Err("Select an existing engagement with a real plan directory.".into());
    }
    let destination = plan.join("roe.json");
    if destination.is_symlink() {
        return Err("plan/roe.json must not be a symlink.".into());
    }
    if destination.exists() {
        return Err(
            "plan/roe.json already exists; provisioning never overwrites authorization.".into(),
        );
    }
    publish(&payload, &plan, &destination)
}

/// A private file next to its destination, removed when it goes out of scope.
struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0) {
            eprintln!("cannot remove {}: {error}", self.0.display());
        }
    }
}

/// Links a complete, private file, so readers never see part of it and a
/// document that appears in the meantime is not replaced.
fn publish(payload: &[u8], plan: &Path, destination: &Path) -> Result<(), String> {
    let path = plan.join(format!(".roe-{}", uuid::Uuid::new_v4()));
    let failed = |error: io::Error| os_error(&path, error).message;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path).map_err(failed)?;
    let _staged = Staged(path.clone());
    protect(&file).map_err(failed)?;
    file.write_all(payload).map_err(failed)?;
    file.sync_all().map_err(failed)?;
    fs::hard_link(&path, destination).map_err(|error| link_error(&path, destination, error))
}

/// Python names both files when a link cannot be made.
fn link_error(path: &Path, destination: &Path, error: io::Error) -> String {
    let message = os_error(path, error).message;
    format!("{message} -> '{}'", destination.display())
}

/// Lets only the owner read the file, before anything is written to it.
#[cfg(unix)]
fn protect(file: &fs::File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

/// A Windows file needs its access list replaced, which is not implemented
/// here. Nothing is written without it.
#[cfg(not(unix))]
fn protect(_file: &fs::File) -> io::Result<()> {
    Err(io::Error::other(
        "a private file cannot be made on this system; use the Python command",
    ))
}

#[cfg(test)]
mod tests;
