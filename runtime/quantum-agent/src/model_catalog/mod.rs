//! Generates model routes and picker lists from the reviewed public catalog
//! and the local product overlay. It reads local files only.

mod node;
mod reader;
mod render;
mod schema;
mod yaml;

use std::fmt;
use std::fs;
use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::click::Command;
use crate::python_file::universal_newlines;
use crate::python_json::loads_finite;
use schema::{Catalog, Overlay, pinned_sha256};

const HELP: &str = "
 Usage: model-catalog [OPTIONS]

╭─ Options ────────────────────────────────────────────────────────────────────╮
│ --check    --no-check      [default: no-check]                               │
│ --root     PATH            Repository to read and write [default: .]         │
│ --help                     Show this message and exit.                       │
╰──────────────────────────────────────────────────────────────────────────────╯
";

/// Why nothing, or not everything, was generated.
#[derive(Debug)]
pub struct Failure {
    kind: &'static str,
    message: String,
}

impl Failure {
    fn new(kind: &'static str, message: impl Into<String>) -> Self {
        let message = message.into();
        Self { kind, message }
    }

    fn catalog(message: impl Into<String>) -> Self {
        Self::new("CatalogError", message)
    }

    fn file(path: &Path, error: &std::io::Error) -> Self {
        Self::new("OSError", format!("{error}: '{}'", path.display()))
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for Failure {}

impl From<reader::Invalid> for Failure {
    fn from(error: reader::Invalid) -> Self {
        Self::new("ValidationError", error.to_string())
    }
}

fn read(path: &Path) -> Result<Vec<u8>, Failure> {
    fs::read(path).map_err(|error| Failure::file(path, &error))
}

fn text(bytes: Vec<u8>) -> Result<String, Failure> {
    String::from_utf8(bytes).map_err(|error| Failure::new("UnicodeDecodeError", error.to_string()))
}

fn json(bytes: Vec<u8>) -> Result<Value, Failure> {
    loads_finite(&text(bytes)?)
        .map_err(|error| Failure::new("ValidationError", format!("Invalid JSON: {error}")))
}

/// Writes the generated files below `root`, or with `check` fails when one of
/// them differs. Returns the line to print.
pub fn generate(root: &Path, check: bool) -> Result<String, Failure> {
    let sources = root.join("model-catalog");
    let pinned = read(&sources.join("catalog.json"))?;
    let digest = format!("{:x}", Sha256::digest(&pinned));
    let catalog = Catalog::new(&json(pinned)?)?;
    let overlay = Overlay::new(&json(read(&sources.join("overlay.json"))?)?)?;
    if overlay.product == "saas" {
        let lock = json(read(&sources.join("upstream.lock.json"))?)?;
        if pinned_sha256(&lock)? != digest {
            return Err(Failure::catalog("Pinned catalog hash mismatch"));
        }
    }
    let files = render::files(&catalog, &overlay)?;
    for (path, content) in &files {
        let destination = root.join(path);
        if check {
            let current = universal_newlines(&text(read(&destination)?)?);
            if current != *content {
                return Err(Failure::catalog(format!("Generated drift: {path}")));
            }
        } else {
            write(&destination, content)?;
        }
    }
    Ok(format!(
        "{}: {} public models, {} outputs; {}",
        overlay.product,
        catalog.models.len(),
        files.len(),
        if check { "clean" } else { "generated" }
    ))
}

fn write(path: &Path, content: &str) -> Result<(), Failure> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| Failure::file(parent, &error))?;
    }
    fs::write(path, content).map_err(|error| Failure::file(path, &error))
}

/// What one command line prints and exits with.
#[derive(Debug, PartialEq)]
pub struct Reply {
    pub stdout: String,
    pub stderr: String,
    pub code: u8,
}

const COMMAND: Command = Command {
    name: "model-catalog",
    typer: false,
    values: &["--root"],
    switches: &["--check"],
};

/// Runs the command line `args`, which does not include the program name.
pub fn run(args: &[String]) -> Reply {
    let options = match COMMAND.parse(args) {
        Ok(options) => options,
        Err(message) => {
            return Reply {
                stdout: String::new(),
                stderr: COMMAND.usage(&message),
                code: 2,
            };
        }
    };
    if options.help {
        return Reply {
            stdout: HELP.into(),
            stderr: String::new(),
            code: 0,
        };
    }
    let root = Path::new(options.value("--root").unwrap_or("."));
    match generate(root, options.is_on("--check")) {
        Ok(line) => Reply {
            stdout: line + "\n",
            stderr: String::new(),
            code: 0,
        },
        Err(failure) => Reply {
            stdout: String::new(),
            stderr: format!("{failure}\n"),
            code: 1,
        },
    }
}

#[cfg(test)]
mod tests;
