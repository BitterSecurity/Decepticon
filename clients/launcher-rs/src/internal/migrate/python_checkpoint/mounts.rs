//! Refuses a store that a running container can still write to. The program
//! itself mounts it for reading only and could not notice.

use std::path::Path;

use super::engine;
use super::store::Store;
use crate::internal::platform::go::{self, Command, Context, Error, Result};
use crate::internal::platform::gojson::{self, go_struct};

go_struct! {
    pub(super) struct Mount = "migrate.dockerSourceMount" {
        pub(super) kind: String = "Type", "Type";
        pub(super) name: String = "Name", "Name";
        pub(super) source: String = "Source", "Source";
    }
}

pub(super) fn refuse_running(store: &Store) -> Result<()> {
    let Some(engine) = engine() else {
        return match store {
            Store::Directory(_) => Ok(()),
            Store::Volume(_) => Err(Error::new(
                "cannot check running users of Python checkpoint volume: container runtime unavailable",
            )),
        };
    };
    let ids = ask(
        &engine,
        &["ps", "--format", "{{.ID}}"],
        "check running users of Python checkpoint source",
    )?;
    for id in String::from_utf8_lossy(&ids).split_whitespace() {
        let mounts = ask(
            &engine,
            &["inspect", "--format", "{{json .Mounts}}", id],
            "inspect running container mounts",
        )?;
        let mounts: Vec<Mount> = gojson::unmarshal(&mounts)
            .map_err(|err| err.wrap("decode running container mounts"))?;
        for mount in mounts {
            let used = mount
                .holds(store)
                .map_err(|err| err.wrap("resolve Python checkpoint source and running mount"))?;
            if used {
                return Err(Error::new(
                    "Python checkpoint source is mounted by a running container; stop the legacy writer before decepticon migrate",
                ));
            }
        }
    }
    Ok(())
}

fn ask(engine: &str, args: &[&str], what: &str) -> Result<Vec<u8>> {
    let output = Command::new(engine, args).combined_output(&Context::background());
    output.result.map_err(|err| {
        let text = String::from_utf8_lossy(&output.stdout);
        Error::new(format!("{what}: {err}: {}", text.trim()))
    })?;
    Ok(output.stdout)
}

fn real(path: &Path) -> Result<std::path::PathBuf> {
    std::fs::canonicalize(path).map_err(|err| Error::file("lstat", path, &err))
}

impl Mount {
    pub(super) fn holds(&self, store: &Store) -> Result<bool> {
        let directory = match store {
            Store::Volume(name) => return Ok(self.kind == "volume" && self.name == *name),
            Store::Directory(path) => path,
        };
        let source = Path::new(&self.source);
        let source = match self.kind.as_str() {
            "bind" => {
                let directory = real(directory)?;
                return Ok(directory.starts_with(real(source)?));
            }
            "volume" => go::clean(source),
            _ => return Ok(false),
        };
        let directory = real(directory)?;
        if !source.is_absolute() {
            return Err(Error::new(format!(
                "Rel: can't make {} relative to {}",
                directory.display(),
                self.source
            )));
        }
        Ok(directory.starts_with(source))
    }
}
