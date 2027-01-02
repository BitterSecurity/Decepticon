//! Protect private inputs in diagnostics from offline data utilities.
#![forbid(unsafe_code)]

use std::io;
use std::process::{Command, Stdio};

/// Return the exact output bytes on success. A failed reader may quote paths,
/// connection details or row data on either stream. Only expose a static
/// operation label and the operating system's error kind or exit status.
/// Use this for non-interactive commands that require no standard input.
pub fn read_stdout(command: &mut Command, failure: &'static str) -> io::Result<Vec<u8>> {
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| io::Error::new(error.kind(), format!("{failure}: {}", error.kind())))?;
    if !output.status.success() {
        return Err(io::Error::other(format!("{failure}: {}", output.status)));
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_reader_keeps_the_error_kind_but_omits_arguments_and_paths() {
        let mut command = Command::new("missing-reader-fixture/private-path");
        let error = read_stdout(command.arg("private-argument"), "read failed").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().starts_with("read failed"));
        assert!(!format!("{error:?}").contains("private"));
    }

    #[test]
    #[cfg(unix)]
    fn successful_read_preserves_binary_bytes_without_diagnostics() {
        let mut command = Command::new("sh");
        command.args(["-c", r"printf 'a\000\377\r\n'; echo private-warning >&2"]);
        assert_eq!(
            read_stdout(&mut command, "read failed").unwrap(),
            b"a\0\xff\r\n"
        );
    }

    #[test]
    #[cfg(unix)]
    fn failure_discards_both_streams_and_keeps_the_status() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo private-row; echo private-error >&2; exit 7"]);
        let error = read_stdout(&mut command, "read failed").unwrap_err();
        assert!(error.to_string().contains("read failed"));
        assert!(error.to_string().contains('7'));
        assert!(!format!("{error:?}").contains("private"));
    }
}
