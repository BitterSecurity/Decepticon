//! Python's file access and its error messages, for ported tools that show those
//! messages to the model.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use quantum_agent_harness::prelude::Fail;

use crate::python_tool::python_error;
use crate::python_value::python_repr_str;

/// The classes `except OSError` catches, as produced by [`os_fail`].
pub(crate) const OS_ERRORS: [&str; 5] = [
    "OSError",
    "FileNotFoundError",
    "PermissionError",
    "IsADirectoryError",
    "NotADirectoryError",
];

/// Python `except (OSError, <kinds>) as e`: gives `str(e)`, or passes the error on.
pub(crate) fn caught(error: Fail, kinds: &[&str]) -> Result<String, Fail> {
    match error {
        Fail::Py(kind, message) if OS_ERRORS.contains(&kind) || kinds.contains(&kind) => {
            Ok(message)
        }
        other => Err(other),
    }
}

/// Python `str(pathlib.Path(path))` on a POSIX host.
pub(crate) fn path_text(path: &str) -> String {
    let root = match path.bytes().take_while(|byte| *byte == b'/').count() {
        0 => "",
        2 => "//",
        _ => "/",
    };
    let parts: Vec<_> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let text = format!("{root}{}", parts.join("/"));
    if text.is_empty() { ".".into() } else { text }
}

/// Python `pathlib.Path(text)`, which drops `.` parts and repeated slashes.
pub(crate) fn python_path(text: &str) -> PathBuf {
    path_text(text).into()
}

/// Python `Path(text).resolve()`: links are followed, missing parts are kept.
pub(crate) fn resolve(text: &str) -> Result<PathBuf, Fail> {
    let start = std::env::current_dir().map_err(|error| os_fail(&error, Path::new(".")))?;
    let mut resolved = PathBuf::new();
    for part in start.join(text).components() {
        match part {
            Component::ParentDir => {
                resolved.pop();
            }
            part => resolved.push(part),
        }
        if resolved.is_symlink()
            && let Ok(target) = resolved.canonicalize()
        {
            resolved = target;
        }
    }
    Ok(resolved)
}

/// The paths in a directory, in the order the system lists them.
pub(crate) fn read_dir(path: &Path) -> Result<Vec<PathBuf>, Fail> {
    fs::read_dir(path)
        .and_then(|entries| entries.map(|entry| Ok(entry?.path())).collect())
        .map_err(|error| os_fail(&error, path))
}

/// The exception for a failed operation on `path`.
pub(crate) fn os_fail(error: &std::io::Error, path: &Path) -> Fail {
    let Some(code) = error.raw_os_error() else {
        return python_error("ValueError", "embedded null byte");
    };
    let kind = match error.kind() {
        ErrorKind::NotFound => "FileNotFoundError",
        ErrorKind::PermissionDenied => "PermissionError",
        ErrorKind::IsADirectory => "IsADirectoryError",
        ErrorKind::NotADirectory => "NotADirectoryError",
        _ => "OSError",
    };
    let text = error.to_string();
    let reason = text.split(" (os error").next().unwrap_or(&text);
    let path = python_repr_str(&path.to_string_lossy());
    python_error(kind, format!("[Errno {code}] {reason}: {path}"))
}

pub(crate) fn read_bytes(path: &Path) -> Result<Vec<u8>, Fail> {
    fs::read(path).map_err(|error| os_fail(&error, path))
}

pub(crate) fn decode_utf8(bytes: Vec<u8>) -> Result<String, Fail> {
    String::from_utf8(bytes).map_err(|error| {
        let start = error.utf8_error().valid_up_to();
        let bytes = error.as_bytes();
        let (end, reason) = match error.utf8_error().error_len() {
            None => (bytes.len(), "unexpected end of data"),
            Some(length) if matches!(bytes[start], 0xc2..=0xf4) => {
                (start + length, "invalid continuation byte")
            }
            Some(length) => (start + length, "invalid start byte"),
        };
        let place = if end - start == 1 {
            format!("byte 0x{:02x} in position {start}", bytes[start])
        } else {
            format!("bytes in position {start}-{}", end - 1)
        };
        python_error(
            "UnicodeDecodeError",
            format!("'utf-8' codec can't decode {place}: {reason}"),
        )
    })
}

/// Python universal newlines: `\r\n` and `\r` read as `\n`.
pub(crate) fn universal_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Python `path.read_text(encoding="utf-8")`.
pub(crate) fn read_text(path: &Path) -> Result<String, Fail> {
    decode_utf8(read_bytes(path)?).map(|text| universal_newlines(&text))
}

/// Python `path.read_text(encoding="utf-8", errors="replace")`.
pub(crate) fn read_text_lossy(path: &Path) -> Result<String, Fail> {
    Ok(universal_newlines(&String::from_utf8_lossy(&read_bytes(
        path,
    )?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python_text::splitlines;
    use serde_json::{Value, json};

    fn recorded(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn paths_match_recorded_python_results() {
        let text = recorded(include_str!("../fixtures/parity-units/text.json"));
        for case in text["paths"].as_array().unwrap() {
            let input = case["input"].as_str().unwrap();
            assert_eq!(path_text(input), case["path"], "{input:?}");
        }
    }

    #[test]
    fn reading_text_matches_recorded_python_results() {
        let values = recorded(include_str!("../fixtures/parity-units/python_values.json"));
        let workspace = tempfile::tempdir().unwrap();
        for case in values["read_text"].as_array().unwrap() {
            let path = workspace.path().join("case");
            let bytes: Vec<u8> = serde_json::from_value(case["bytes"].clone()).unwrap();
            fs::write(&path, bytes).unwrap();
            let actual = match read_text(&path) {
                Ok(text) => json!({"lines": splitlines(&text)}),
                Err(Fail::Py(kind, message)) => json!({"raises": kind, "message": message}),
                Err(other) => panic!("{other:?}"),
            };
            assert_eq!(actual, case["expected"], "{}", case["bytes"]);
        }
    }
}
