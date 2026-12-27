//! Finds the store of the Python server, in a directory or a Compose volume.

use std::path::{Path, PathBuf};

use super::engine;
use crate::internal::infracontrol::compose_project_name;
use crate::internal::platform::go::{self, Command, Context, Error, Result};

const SOURCE_ENV: &str = "DECEPTICON_PYTHON_CHECKPOINT_SOURCE";
const IMAGE: &str = "alpine:3.20";
const FIND: &str = r#"for d in /store /store/.langgraph_api; do test -f "$d/.langgraph_ops.pckl" || continue; set -- "$d"/.langgraph_checkpoint.*.pckl; test -f "$1" && exit 0; done; exit 1"#;

#[derive(Debug, PartialEq)]
pub(super) enum Store {
    Directory(PathBuf),
    Volume(String),
}

impl Store {
    pub(super) fn locate(home: &Path) -> Option<Self> {
        let named = go::getenv(SOURCE_ENV);
        if !named.trim().is_empty() {
            return resolve(Path::new(named.trim())).map(Self::Directory);
        }
        let known = [
            home.join(".langgraph_api"),
            home.join("langgraph_data"),
            copied(home),
        ];
        if let Some(directory) = known.iter().find_map(|path| resolve(path)) {
            return Some(Self::Directory(directory));
        }
        let volume = format!("{}_langgraph_data", compose_project_name());
        volume_has_store(&volume).then_some(Self::Volume(volume))
    }

    /// A directory with the store. A volume is copied out first.
    pub(super) fn into_directory(self, home: &Path) -> Result<PathBuf> {
        let path = match self {
            Self::Directory(path) => path,
            Self::Volume(volume) => {
                let path = copied(home);
                copy_volume(&volume, &path)?;
                path
            }
        };
        resolve(&path).ok_or_else(|| Error::new("SOURCE is not a stopped .langgraph_api store"))
    }
}

/// Where the content of a volume goes.
fn copied(home: &Path) -> PathBuf {
    home.join("python-checkpoint-migrate").join("source")
}

pub(super) fn resolve(path: &Path) -> Option<PathBuf> {
    let nested = path.join(".langgraph_api");
    if is_store(path) {
        return Some(path.to_path_buf());
    }
    is_store(&nested).then_some(nested)
}

pub(super) fn is_store(directory: &Path) -> bool {
    if !go::exists(directory.join(".langgraph_ops.pckl")) {
        return false;
    }
    let names = std::fs::read_dir(directory).into_iter().flatten().flatten();
    names.map(|entry| entry.file_name()).any(|name| {
        let name = name.to_string_lossy();
        let rest = name.strip_prefix(".langgraph_checkpoint.");
        rest.is_some_and(|rest| rest.ends_with(".pckl"))
    })
}

fn volume_has_store(volume: &str) -> bool {
    let Some(engine) = engine() else {
        return false;
    };
    let succeeds = |args: &[&str]| {
        let run = Command::new(&engine, args).run(&Context::background());
        run.is_ok()
    };
    let mount = format!("{volume}:/store:ro");
    succeeds(&["volume", "inspect", volume])
        && succeeds(&["run", "--rm", "-v", &mount, IMAGE, "sh", "-c", FIND])
}

fn copy_volume(volume: &str, to: &Path) -> Result<()> {
    let engine = engine()
        .ok_or_else(|| Error::new(format!("no container runtime to read volume {volume}")))?;
    go::mkdir_all(to, 0o700)?;
    let from = format!("{volume}:/from:ro");
    let to = format!("{}:/to", to.display());
    let copy = "cp -a /from/. /to/";
    let args = [
        "run", "--rm", "-v", &from, "-v", &to, IMAGE, "sh", "-c", copy,
    ];
    let output = Command::new(engine, &args).combined_output(&Context::background());
    output.result.map_err(|err| {
        let text = String::from_utf8_lossy(&output.stdout);
        Error::new(format!("copy volume {volume}: {err}: {}", text.trim()))
    })
}
