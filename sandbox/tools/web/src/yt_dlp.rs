use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;

use tokio::process::Command;
use tokio::time::timeout;

use crate::phase0::{YtDlpError, YtDlpOutput, YtDlpRequest};

pub(crate) async fn run(
    executable: &Path,
    request: YtDlpRequest<'_>,
) -> Result<YtDlpOutput, YtDlpError> {
    let mut command = Command::new(executable);
    command
        .arg("--dump-json")
        .arg("--skip-download")
        .arg(request.url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = timeout(request.timeout, command.output())
        .await
        .map_err(|_| YtDlpError::Exception("TimeoutExpired".to_owned()))?
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound => YtDlpError::MissingBinary,
            ErrorKind::PermissionDenied => YtDlpError::Exception("PermissionError".to_owned()),
            _ => YtDlpError::Exception("OSError".to_owned()),
        })?;
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| YtDlpError::Exception("UnicodeDecodeError".to_owned()))?;
    let stderr = String::from_utf8(output.stderr)
        .map_err(|_| YtDlpError::Exception("UnicodeDecodeError".to_owned()))?;

    Ok(YtDlpOutput {
        return_code: output.status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[cfg(unix)]
    use std::fs;

    use super::*;

    #[tokio::test]
    async fn missing_binary_matches_python_route() {
        let directory = tempfile::tempdir().unwrap();
        let error = run(
            &directory.path().join("missing-yt-dlp"),
            YtDlpRequest {
                url: "https://youtube.com/watch?v=abc",
                timeout: Duration::from_secs(1),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error, YtDlpError::MissingBinary);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fixed_arguments_and_output_are_captured() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("yt-dlp");
        fs::write(
            &executable,
            b"#!/bin/sh\n[ \"$1\" = '--dump-json' ] || exit 21\n[ \"$2\" = '--skip-download' ] || exit 22\n[ \"$3\" = 'https://youtube.com/watch?v=abc' ] || exit 23\nprintf '{\"id\":\"abc\"}\\n'\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();

        let output = run(
            &executable,
            YtDlpRequest {
                url: "https://youtube.com/watch?v=abc",
                timeout: Duration::from_secs(1),
            },
        )
        .await
        .unwrap();
        assert_eq!(output.return_code, 0);
        assert_eq!(output.stdout, "{\"id\":\"abc\"}\n");
        assert_eq!(output.stderr, "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_reports_python_exception() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("yt-dlp");
        fs::write(&executable, b"#!/bin/sh\nsleep 1\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();

        let error = run(
            &executable,
            YtDlpRequest {
                url: "https://youtube.com/watch?v=abc",
                timeout: Duration::from_millis(50),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error, YtDlpError::Exception("TimeoutExpired".to_owned()));
    }
}
