//! Editing a draft in the user's editor.

use std::path::Path;
use std::process::{Command, ExitStatus};

use crate::env::Env;
use crate::error::{Error, Result};
use crate::js;
use crate::paths;
use crate::utils::write_private;

/// Split editor flags without a shell: substitutions and operators stay literal.
pub fn editor_arguments(command: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quote = None;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            token.push(ch);
            escaped = false;
        } else if ch == '\\' && quote != Some('\'') {
            escaped = true;
        } else if quote == Some(ch) {
            quote = None;
        } else if quote.is_some() {
            token.push(ch);
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if !js::is_space(ch) {
            token.push(ch);
        } else if !token.is_empty() {
            tokens.push(std::mem::take(&mut token));
        }
    }
    if quote.is_some() || escaped {
        return Err(Error::type_error(
            "Unclosed quote or escape in EDITOR/VISUAL",
        ));
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    Ok(tokens)
}

fn describe(status: ExitStatus) -> String {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        // `Signal::TERM`, in quotes.
        let signal = rustix::process::Signal::from_named_raw(signal);
        let name = signal.map(|signal| format!("{signal:?}"));
        let name = name.as_deref().and_then(|name| name.split("::").nth(1));
        return name.map_or_else(
            || "null".into(),
            |name| format!("SIG{}", name.trim_end_matches('"')),
        );
    }
    status
        .code()
        .map_or_else(|| "null".into(), |code| code.to_string())
}

fn run(env: &Env, command: &str, args: &[String], path: &Path) -> Result<String> {
    let result = Command::new(command)
        .args(args)
        .arg(path)
        .env_clear()
        .envs(env.pairs())
        .status();
    let status = result.map_err(|error| {
        let shown = Error::io(&error, "", "");
        let code = shown.code.unwrap_or("UNKNOWN");
        Error::new(format!("spawnSync {command} {code}"))
    })?;
    if !status.success() {
        let status = describe(status);
        return Err(Error::new(format!("Editor exited with status {status}")));
    }
    let bytes =
        std::fs::read(path).map_err(|error| Error::io(&error, "open", &paths::text(path)))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.strip_suffix('\n').unwrap_or(&text).into())
}

/// Run `$VISUAL`, `$EDITOR` or `vi` on a private copy and return the result.
/// Blocks: the editor owns the terminal until it exits.
pub fn edit_externally(env: &Env, text: &str) -> Result<String> {
    let editor = env.non_empty("VISUAL").or_else(|| env.non_empty("EDITOR"));
    let arguments = editor_arguments(editor.as_deref().unwrap_or("vi"))?;
    let Some((command, args)) = arguments.split_first() else {
        return Err(Error::type_error("EDITOR/VISUAL must name an executable"));
    };
    let directory = private_temporary_directory(env, "decepticon-draft-")?;
    let path = directory.join("draft.md");
    let result =
        write_private(&paths::text(&path), text).and_then(|()| run(env, command, args, &path));
    let removed = std::fs::remove_dir_all(&directory)
        .map_err(|error| Error::io(&error, "rm", &paths::text(&directory)));
    let text = result?;
    removed?;
    Ok(text)
}

/// `mkdtempSync(join(tmpdir(), prefix))`.
fn private_temporary_directory(env: &Env, prefix: &str) -> Result<std::path::PathBuf> {
    let base = if cfg!(windows) {
        std::env::temp_dir()
    } else {
        let name = ["TMPDIR", "TMP", "TEMP"];
        let found = name.iter().find_map(|name| env.non_empty(name));
        found.unwrap_or_else(|| "/tmp".into()).into()
    };
    let random = uuid::Uuid::new_v4().simple().to_string();
    let path = base.join(format!("{prefix}{}", &random[..12]));
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(&path)
        .map_err(|error| Error::io(&error, "mkdtemp", &paths::text(&path)))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_quoted_arguments_and_shell_characters_as_literals() {
        let command = r#""/path with spaces/editor" --wait "$(touch /tmp/nope)""#;
        let expected = ["/path with spaces/editor", "--wait", "$(touch /tmp/nope)"];
        assert_eq!(editor_arguments(command).expect("arguments"), expected);
        assert_eq!(
            editor_arguments(r"a\ b 'c\'").expect("arguments"),
            ["a b", r"c\"]
        );
        assert!(editor_arguments("vi 'x").is_err());
        assert!(editor_arguments("vi \\").is_err());
    }

    #[cfg(unix)]
    fn edit(script: &str) -> (Result<String>, usize) {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("directory");
        let path = root.path().join("my editor");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).expect("mode");
        let temporary = root.path().join("tmp");
        std::fs::create_dir(&temporary).expect("tmp");
        let env = Env::from_pairs([
            ("PATH".to_owned(), std::env::var("PATH").expect("path")),
            (
                "VISUAL".to_owned(),
                format!("\"{}\" --flag", path.display()),
            ),
            ("TMPDIR".to_owned(), paths::text(&temporary)),
        ]);
        let result = edit_externally(&env, "original\n");
        let left = std::fs::read_dir(&temporary).expect("tmp").count();
        (result, left)
    }

    #[cfg(unix)]
    #[test]
    fn returns_the_edited_text_and_removes_the_copy() {
        let (result, left) = edit(r#"[ "$1" = --flag ] && printf 'edited\n\n' > "$2""#);
        assert_eq!((result, left), (Ok("edited\n".into()), 0));
        let (result, _) = edit(
            r#"stat -c '%a' "$2" > "$2.mode"; cat "$2" "$2.mode" > "$2.new"; mv "$2.new" "$2""#,
        );
        assert_eq!(result, Ok("original\n600".into()));
    }

    #[cfg(unix)]
    #[test]
    fn reports_editors_that_fail() {
        for (script, message) in [
            ("exit 3", "Editor exited with status 3"),
            ("kill -TERM $$", "Editor exited with status SIGTERM"),
        ] {
            let (result, left) = edit(script);
            assert_eq!(
                (result.expect_err("error").message.as_str(), left),
                (message, 0)
            );
        }
        let env = Env::from_pairs([("EDITOR", "/missing/editor"), ("VISUAL", "")]);
        let error = edit_externally(&env, "").expect_err("error");
        assert_eq!(error.message, "spawnSync /missing/editor ENOENT");
        let env = Env::from_pairs([("EDITOR", " ")]);
        let error = edit_externally(&env, "").expect_err("error");
        assert_eq!(error.message, "EDITOR/VISUAL must name an executable");
    }
}
