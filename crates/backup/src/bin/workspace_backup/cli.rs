//! Argument parsing and path display compatible with the offline Python tool.
use std::ffi::OsString;
use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub(super) const USAGE: &str =
    "usage: workspace_backup [-h] {backup,inspect,validate,restore} SOURCE [TARGET]";

pub(super) enum Command {
    Inspect(OsString),
    Transfer {
        action: &'static str,
        source: OsString,
        target: OsString,
    },
}

pub(super) fn parse_args(
    args: impl IntoIterator<Item = OsString>,
) -> Result<Option<Command>, String> {
    let mut operands = Vec::new();
    let mut options = true;
    for arg in args {
        if options {
            match arg.as_bytes() {
                b"-h" | b"--h" | b"--he" | b"--hel" | b"--help" => return Ok(None),
                b"--" => {
                    options = false;
                    continue;
                }
                bytes if bytes.len() > 1 && bytes.starts_with(b"-") => {
                    return Err(format!("unrecognized option {arg:?}"));
                }
                _ => {}
            }
        }
        operands.push(arg);
    }
    let Some(action) = operands.first() else {
        return Err("expected ACTION SOURCE [TARGET]".to_owned());
    };
    match action.as_bytes() {
        b"inspect" => {
            let [_, source]: [OsString; 2] = operands
                .try_into()
                .map_err(|_| "inspect takes only a backup path".to_owned())?;
            Ok(Some(Command::Inspect(source)))
        }
        b"backup" | b"validate" | b"restore" => {
            let [action, source, target]: [OsString; 3] = operands
                .try_into()
                .map_err(|_| "expected ACTION SOURCE TARGET".to_owned())?;
            let action = match action.as_bytes() {
                b"backup" => "backup",
                b"validate" => "validate",
                b"restore" => "restore",
                _ => unreachable!(),
            };
            Ok(Some(Command::Transfer {
                action,
                source,
                target,
            }))
        }
        _ => Err(format!("invalid action {action:?}")),
    }
}

pub(super) fn path_repr(path: &Path) -> String {
    let path: PathBuf = path.components().collect();
    let bytes = path.as_os_str().as_bytes();
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    // Python repr escapes Unicode separators and other non-printables except ASCII space.
    let nonprintable = regex::Regex::new(r"[\p{Z}\p{C}]").unwrap();
    let mut repr = String::with_capacity(bytes.len() + 2);
    repr.push(quote);
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            match ch {
                '\t' => repr.push_str(r"\t"),
                '\n' => repr.push_str(r"\n"),
                '\r' => repr.push_str(r"\r"),
                '\\' => repr.push_str(r"\\"),
                '\'' | '"' => {
                    if ch == quote {
                        repr.push('\\');
                    }
                    repr.push(ch);
                }
                ' ' => repr.push(' '),
                _ if nonprintable.is_match(ch.encode_utf8(&mut [0; 4])) => {
                    let code = u32::from(ch);
                    match code {
                        0..=0xff => write!(repr, "\\x{code:02x}").unwrap(),
                        0x100..=0xffff => write!(repr, "\\u{code:04x}").unwrap(),
                        _ => write!(repr, "\\U{code:08x}").unwrap(),
                    }
                }
                _ => repr.push(ch),
            }
        }
        // Python decodes invalid UTF-8 bytes as surrogate escapes on Unix.
        for byte in chunk.invalid() {
            write!(repr, "\\udc{byte:02x}").unwrap();
        }
    }
    repr.push(quote);
    repr
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn separator_preserves_option_like_paths_and_raw_bytes() {
        let raw = OsString::from_vec(b"-\xff".to_vec());
        let args = ["backup".into(), "--".into(), "--help".into(), raw.clone()];
        let Some(Command::Transfer {
            action,
            source,
            target,
        }) = parse_args(args).unwrap()
        else {
            panic!("expected a transfer");
        };
        assert_eq!(action, "backup");
        assert_eq!(source, "--help");
        assert_eq!(target, raw);
        assert_eq!(path_repr(Path::new(&target)), r"'-\udcff'");
    }

    #[test]
    fn help_and_usage_errors_are_distinct() {
        assert!(
            parse_args(["inspect".into(), "--he".into()])
                .unwrap()
                .is_none()
        );
        assert_eq!(
            parse_args(["inspect".into()]).err().as_deref(),
            Some("inspect takes only a backup path")
        );
        assert_eq!(
            parse_args(["restore".into(), "src".into()])
                .err()
                .as_deref(),
            Some("expected ACTION SOURCE TARGET")
        );
    }
}
