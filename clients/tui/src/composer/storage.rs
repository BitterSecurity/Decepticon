//! The draft and input history saved for each server and engagement.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::env::Env;
use crate::error::{Error, Result};
use crate::js;
use crate::paths;
use crate::utils::export_session::create_private_directory;
use crate::utils::{sha256_hex, state_dir, write_private};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    pub draft: String,
    pub history: Vec<String>,
}

pub fn composer_path(env: &Env, engagement: &str) -> PathBuf {
    let server = env.get("DECEPTICON_API_URL");
    let server = server.as_deref().unwrap_or("http://localhost:2024");
    let name = sha256_hex(format!("{server}\n{engagement}").as_bytes());
    state_dir(env).join("composer").join(format!("{name}.json"))
}

fn parse(value: &Value) -> Option<Memory> {
    let history = value.get("history")?.as_array()?;
    let history = history.iter().map(|item| item.as_str().map(str::to_owned));
    Some(Memory {
        draft: value.get("draft")?.as_str()?.into(),
        history: history.collect::<Option<_>>()?,
    })
}

/// A missing file is an empty memory; a damaged one is an error.
pub fn load(path: &Path) -> Result<Memory> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Memory::default());
        }
        Err(error) => return Err(Error::io(&error, "open", &paths::text(path))),
    };
    let value = js::parse(&String::from_utf8_lossy(&bytes)).map_err(Error::syntax)?;
    parse(&value).ok_or_else(|| Error::type_error("Invalid composer state"))
}

/// Replace the file in one step; only the owner may read it.
pub fn save(path: &Path, draft: &str, history: &[String]) -> Result<()> {
    if let Some(directory) = path.parent() {
        create_private_directory(directory)?;
    }
    let name = paths::text(path);
    let temporary = format!("{name}.{}.tmp", std::process::id());
    let memory = json!({ "draft": draft, "history": history });
    write_private(&temporary, &js::stringify(&memory))?;
    std::fs::rename(&temporary, path)
        .map_err(|error| Error::io(&error, "rename", &format!("{temporary}' -> '{name}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_draft_and_history_for_each_engagement() {
        let root = tempfile::tempdir().expect("directory");
        let first = root.path().join("composer").join("first.json");
        let second = root.path().join("composer").join("second.json");
        save(&first, "alpha\nbeta", &["previous".into()]).expect("save");
        save(&second, "other", &[]).expect("save");
        let memory = |draft: &str, history: &[&str]| Memory {
            draft: draft.into(),
            history: history.iter().map(|item| (*item).into()).collect(),
        };
        assert_eq!(load(&first), Ok(memory("alpha\nbeta", &["previous"])));
        assert_eq!(load(&second), Ok(memory("other", &[])));
        assert_eq!(
            std::fs::read_to_string(&first).expect("file"),
            r#"{"draft":"alpha\nbeta","history":["previous"]}"#
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| {
                let metadata = std::fs::metadata(path).expect("metadata");
                metadata.permissions().mode() & 0o777
            };
            assert_eq!(mode(&first), 0o600);
            assert_eq!(mode(first.parent().expect("parent")), 0o700);
        }
    }

    #[test]
    fn reports_a_damaged_file() {
        let root = tempfile::tempdir().expect("directory");
        let path = root.path().join("memory.json");
        assert_eq!(load(&path), Ok(Memory::default()));
        for (text, message) in [
            (r#"{"draft":"a","history":[1]}"#, "Invalid composer state"),
            ("{}", "Invalid composer state"),
            ("", "Unexpected end of JSON input"),
        ] {
            std::fs::write(&path, text).expect("write");
            assert_eq!(load(&path).expect_err("error").message, message);
        }
    }

    #[test]
    fn scopes_the_file_by_server_and_engagement() {
        let env = Env::from_pairs([("DECEPTICON_STATE_DIR", "/state")]);
        // sha256("http://localhost:2024\ndefault")
        let name = sha256_hex(b"http://localhost:2024\ndefault");
        let expected = Path::new("/state/composer").join(format!("{name}.json"));
        assert_eq!(composer_path(&env, "default"), expected);
        env.set("DECEPTICON_API_URL", "http://other");
        assert_ne!(composer_path(&env, "default"), expected);
    }
}
