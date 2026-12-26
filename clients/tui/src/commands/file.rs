//! `/file <path>`: send a file's text as a message.

use std::path::{Path, PathBuf};

use super::types::{Command, CommandContext};
use crate::error::{Error, Result};
use crate::host::Host;
use crate::{http, js, paths};

pub const FILE: Command = Command {
    name: "file",
    description: "Load a prompt from a file and send it",
    aliases: &["f"],
    argument_hint: Some("<path>"),
    is_hidden: false,
    complete: Some(complete),
    execute: |args, context| Box::pin(async move { send_file(js::trim(&args), &*context).await }),
};

/// Suggestions keep the typed directory prefix, because the picker replaces the
/// whole argument.
fn complete(host: &Host, args: &str) -> Vec<String> {
    let raw = js::trim(args);
    if raw.contains(' ') {
        return Vec::new();
    }
    let expanded = match raw.strip_prefix('~') {
        Some(rest) => paths::normalize(Path::new(&format!(
            "{}/{rest}",
            paths::text(&host.env.home())
        ))),
        None => paths::absolute(raw),
    };
    let (directory, base) = if raw.is_empty() || raw.ends_with('/') {
        (expanded.as_path(), String::new())
    } else {
        let base = expanded
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        (expanded.parent().unwrap_or(&expanded), base)
    };
    let prefix = if raw == "~" {
        "~/"
    } else {
        raw.rfind('/').map_or("", |index| &raw[..=index])
    };
    // An unreadable directory has no suggestions.
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names: Vec<(String, bool)> = entries
        .flatten()
        .map(|entry| {
            let directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
            (entry.file_name().to_string_lossy().into_owned(), directory)
        })
        .filter(|(name, _)| name.starts_with(&base))
        .collect();
    names.sort();
    let suggest = |(name, directory): (String, bool)| {
        format!("{prefix}{name}{}", if directory { "/" } else { "" })
    };
    names.into_iter().take(50).map(suggest).collect()
}

fn expand(host: &Host, raw: &str) -> PathBuf {
    if raw == "~" {
        return host.env.home();
    }
    match raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        Some(rest) => paths::resolve(&host.env.home(), rest),
        None => paths::absolute(raw),
    }
}

async fn read_text(path: &Path) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| Error::io(&error, "open", &paths::text(path)))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .await
        .map_err(|error| Error::io(&error, "read", ""))?;
    Ok(http::decode(&bytes))
}

async fn send_file(raw: &str, context: &dyn CommandContext) {
    if raw.is_empty() {
        context.add_system_event(
            "Usage: /file <path>  — reads the file and sends its contents as a message.",
        );
        return;
    }
    let path = expand(context.host(), raw);
    let shown = paths::text(&path);
    match read_text(&path).await {
        Ok(content) if js::trim(&content).is_empty() => {
            context.add_system_event(&format!("File is empty: {shown}"));
        }
        Ok(content) => {
            let content = js::trim(&content);
            context.add_system_event(&format!("Loaded {} chars from {shown}", js::len(content)));
            context.submit(content);
        }
        Err(error) => context.add_system_event(&format!("Failed to read file: {}", error.message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Env;

    /// The original changes directory; here the prefix is absolute or `~`.
    #[test]
    fn keeps_the_typed_directory_prefix_in_path_completions() {
        let root = tempfile::tempdir().expect("directory");
        let path = root.path();
        std::fs::create_dir(path.join("sub")).expect("sub");
        std::fs::write(path.join("sub/brief.md"), "x").expect("brief");
        std::fs::write(path.join("top.txt"), "x").expect("top");
        let host = Host::new(Env::from_pairs([("HOME", path.to_string_lossy())])).expect("host");
        let shown = path.to_string_lossy();
        assert_eq!(
            complete(&host, &format!("{shown}/sub/bri")),
            [format!("{shown}/sub/brief.md")]
        );
        assert_eq!(
            complete(&host, &format!("{shown}/sub/")),
            [format!("{shown}/sub/brief.md")]
        );
        assert_eq!(complete(&host, "~/"), ["~/sub/", "~/top.txt"]);
        // As in the original, a bare `~` looks beside the home directory.
        let home = path.file_name().expect("name").to_string_lossy();
        assert_eq!(complete(&host, "~"), [format!("~/{home}/")]);
        assert_eq!(complete(&host, "~/to"), ["~/top.txt"]);
        assert_eq!(complete(&host, "~/missing/"), Vec::<String>::new());
        assert_eq!(complete(&host, "~/to x"), Vec::<String>::new());
        // A bare name lists the current directory without a prefix.
        assert_eq!(complete(&host, "Cargo.t"), ["Cargo.toml"]);
    }
}
