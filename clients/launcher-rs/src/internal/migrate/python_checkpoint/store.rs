//! Finds the store of the Python server, in a directory or a Compose volume.
//! One that cannot be read or is incomplete is an error and not "no store",
//! because a start would then hide the old threads.

use std::path::{Path, PathBuf};

use super::engine;
use crate::internal::infracontrol::compose_project_name;
use crate::internal::platform::go::{self, Command, Context, Error, Result};

const SOURCE_ENV: &str = "DECEPTICON_PYTHON_CHECKPOINT_SOURCE";
const IMAGE: &str = "alpine:3.20";
pub(super) const PROBE: &str = r#"set -eu
root="$1"
nested=$(find "$root" -mindepth 1 -maxdepth 1 -name .langgraph_api -print)
for d in "$root" "$nested"; do
  [ -n "$d" ] || continue
  ops=$(cd "$d" && find . -mindepth 1 -maxdepth 1 -name .langgraph_ops.pckl -print)
  shard=$(cd "$d" && find . -mindepth 1 -maxdepth 1 -name '.langgraph_checkpoint.*.pckl' -print)
  if [ -n "$ops" ] && [ -n "$shard" ]; then echo found; exit 0; fi
  if [ -n "$ops" ] || [ -n "$shard" ]; then echo incomplete; exit 0; fi
done
echo absent"#;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Store {
    Directory(PathBuf),
    Volume(String),
}

impl Store {
    pub(super) fn locate(home: &Path) -> Result<Option<Self>> {
        let named = go::getenv(SOURCE_ENV);
        let named = named.trim();
        if !named.is_empty() {
            let store = Self::in_directory(Path::new(named))?;
            return store.map(Some).ok_or_else(|| {
                Error::new(format!("Python checkpoint source {named} does not exist"))
            });
        }
        let known = [
            ".langgraph_api",
            "langgraph_data",
            "python-checkpoint-migrate/source",
        ];
        for name in known {
            let store = Self::in_directory(&go::join(&[home, Path::new(name)]))?;
            if store.is_some() {
                return Ok(store);
            }
        }
        let volume = format!("{}_langgraph_data", compose_project_name());
        Ok(volume_has_store(&volume)?.then_some(Self::Volume(volume)))
    }

    /// The store in this directory or in its `.langgraph_api`.
    pub(super) fn in_directory(path: &Path) -> Result<Option<Self>> {
        for path in [path.to_path_buf(), path.join(".langgraph_api")] {
            if is_store(&path)? {
                return Ok(Some(Self::Directory(path)));
            }
        }
        Ok(None)
    }

    pub(super) fn is_present(&self) -> Result<bool> {
        match self {
            Self::Directory(path) => is_store(path),
            Self::Volume(name) => volume_has_store(name),
        }
    }
}

fn is_store(directory: &Path) -> Result<bool> {
    let names = std::fs::read_dir(directory).and_then(|entries| {
        let names = entries.map(|entry| Ok(entry?.file_name()));
        names.collect::<std::io::Result<Vec<_>>>()
    });
    let names = match names {
        Ok(names) => names,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            let store = format!("read Python checkpoint store {}", directory.display());
            return Err(Error::file("open", directory, &err).wrap(store));
        }
    };
    let is_shard = |name: &str| {
        let rest = name.strip_prefix(".langgraph_checkpoint.");
        rest.is_some_and(|rest| rest.ends_with(".pckl"))
    };
    let names: Vec<_> = names.iter().map(|name| name.to_string_lossy()).collect();
    let ops = names.iter().any(|name| name == ".langgraph_ops.pckl");
    let shard = names.iter().any(|name| is_shard(name));
    if ops != shard {
        return Err(Error::new(format!(
            "incomplete Python checkpoint store {}",
            directory.display()
        )));
    }
    Ok(ops)
}

fn volume_has_store(volume: &str) -> Result<bool> {
    let engine = engine().ok_or_else(|| {
        Error::new("cannot inspect Python checkpoint volume: container runtime unavailable")
    })?;
    let ask = |args: &[&str], what: &str| {
        let output = Command::new(&engine, args).combined_output(&Context::background());
        output.result.map_err(|err| err.wrap(what))?;
        Ok::<_, Error>(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let filter = format!("name={volume}");
    let names = ask(
        &["volume", "ls", "--filter", &filter, "--format", "{{.Name}}"],
        "inspect Python checkpoint volume",
    )?;
    // The filter also finds longer names.
    if !names.split_whitespace().any(|name| name == volume) {
        return Ok(false);
    }
    let mount = format!("{volume}:/store:ro");
    let args = [
        "run", "--rm", "-v", &mount, IMAGE, "sh", "-c", PROBE, "probe", "/store",
    ];
    match ask(&args, "read Python checkpoint volume")?.trim() {
        "found" => Ok(true),
        "absent" => Ok(false),
        "incomplete" => Err(Error::new(format!(
            "incomplete Python checkpoint volume {volume}"
        ))),
        _ => Err(Error::new(
            "unexpected Python checkpoint volume inspection result",
        )),
    }
}
