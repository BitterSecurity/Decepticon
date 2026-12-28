//! Last seen and acknowledged Blue notification sequence, per monitor and
//! engagement.

use std::io::ErrorKind;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::{sha256_hex, state_dir};
use crate::env::Env;
use crate::error::{Error, Result};
use crate::schema::Issues;
use crate::{js, paths};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlueCursor {
    pub after: u64,
    pub acknowledged: u64,
}

fn cursor_path(env: &Env, url: &str) -> PathBuf {
    let key = sha256_hex(format!("{url}\n{}", env.text("DECEPTICON_ENGAGEMENT")).as_bytes());
    paths::normalize(
        &state_dir(env)
            .join("blue-cursors")
            .join(format!("{key}.json")),
    )
}

pub fn read_blue_cursor(env: &Env, url: &str) -> Result<BlueCursor> {
    let path = cursor_path(env, url);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BlueCursor::default()),
        Err(error) => return Err(Error::io(&error, "open", &paths::text(&path))),
    };
    let value = js::parse(&String::from_utf8_lossy(&bytes)).map_err(Error::syntax)?;
    parse(&value)
}

fn parse(value: &Value) -> Result<BlueCursor> {
    let mut issues = Issues::default();
    let cursor = issues.object(Some(value), &[]).and_then(|fields| {
        let after = issues.count(fields.get("after"), &["after".into()]);
        let acknowledged = issues.count(fields.get("acknowledged"), &["acknowledged".into()]);
        Some(BlueCursor {
            after: after?,
            acknowledged: acknowledged?,
        })
    });
    issues.finish(cursor)
}

pub fn write_blue_cursor(env: &Env, url: &str, cursor: BlueCursor) -> Result<()> {
    let path = cursor_path(env, url);
    let directory = path.parent().map(paths::text).unwrap_or_default();
    std::fs::create_dir_all(&directory).map_err(|error| Error::io(&error, "mkdir", &directory))?;
    let name = paths::text(&path);
    let temporary = format!("{name}.{}.tmp", std::process::id());
    let contents =
        json!({ "after": cursor.after, "acknowledged": cursor.acknowledged }).to_string();
    super::write_private(&temporary, &contents)?;
    std::fs::rename(&temporary, &path)
        .map_err(|error| Error::io(&error, "rename", &format!("{temporary}' -> '{name}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_per_monitor_and_reports_damage() {
        let directory = tempfile::tempdir().expect("directory");
        let env = Env::from_pairs([
            ("DECEPTICON_STATE_DIR", directory.path().to_string_lossy()),
            ("DECEPTICON_ENGAGEMENT", "case".into()),
        ]);
        assert_eq!(read_blue_cursor(&env, "u"), Ok(BlueCursor::default()));
        let cursor = BlueCursor {
            after: 7,
            acknowledged: 3,
        };
        write_blue_cursor(&env, "u", cursor).expect("write");
        assert_eq!(read_blue_cursor(&env, "u"), Ok(cursor));
        assert_eq!(read_blue_cursor(&env, "other"), Ok(BlueCursor::default()));
        let path = cursor_path(&env, "u");
        assert_eq!(
            std::fs::read_to_string(&path).expect("file"),
            r#"{"after":7,"acknowledged":3}"#
        );
        std::fs::write(&path, r#"{"after":-1}"#).expect("damage");
        let error = read_blue_cursor(&env, "u").expect_err("invalid");
        assert!(error.message.contains("expected number to be >=0"));
        assert!(
            error
                .message
                .contains("expected number, received undefined")
        );
    }
}
