//! The error value shown to operators, mirroring a JavaScript `Error`.

use std::fmt;

/// A JavaScript-shaped error: `name`, `message`, an optional system `code`, and
/// the HTTP status for failed SDK requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub name: &'static str,
    pub message: String,
    pub code: Option<&'static str>,
    pub status: Option<u16>,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self::named("Error", message)
    }

    pub fn named(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            message: message.into(),
            code: None,
            status: None,
        }
    }

    /// `new TypeError(message)`, which `fetch` throws for network failures.
    pub fn type_error(message: impl Into<String>) -> Self {
        Self::named("TypeError", message)
    }

    /// The default `AbortController.abort()` reason.
    pub fn aborted() -> Self {
        Self::named("AbortError", "This operation was aborted")
    }

    /// The `AbortSignal.timeout()` reason.
    pub fn timed_out() -> Self {
        Self::named("TimeoutError", "The operation was aborted due to timeout")
    }

    pub fn syntax(message: impl Into<String>) -> Self {
        Self::named("SyntaxError", message)
    }

    /// A Node file system error: `ENOENT: no such file or directory, open 'x'`.
    pub fn io(error: &std::io::Error, call: &str, path: &str) -> Self {
        let (code, text) = system_error(error);
        let target = if path.is_empty() {
            String::new()
        } else {
            format!(" '{path}'")
        };
        Self {
            name: "Error",
            message: format!("{code}: {text}, {call}{target}"),
            code: Some(code),
            status: None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// libuv's code and text for the errors file and process calls can return.
fn system_error(error: &std::io::Error) -> (&'static str, String) {
    use std::io::ErrorKind as Kind;
    #[cfg(unix)]
    if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
        return ("ELOOP", "too many symbolic links encountered".into());
    }
    let known = match error.kind() {
        Kind::NotFound => ("ENOENT", "no such file or directory"),
        Kind::PermissionDenied if error.raw_os_error() == Some(1) => {
            ("EPERM", "operation not permitted")
        }
        Kind::PermissionDenied => ("EACCES", "permission denied"),
        Kind::AlreadyExists => ("EEXIST", "file already exists"),
        Kind::NotADirectory => ("ENOTDIR", "not a directory"),
        Kind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        Kind::DirectoryNotEmpty => ("ENOTEMPTY", "directory not empty"),
        Kind::CrossesDevices => ("EXDEV", "cross-device link not permitted"),
        Kind::StorageFull => ("ENOSPC", "no space left on device"),
        Kind::ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        Kind::InvalidFilename => ("ENAMETOOLONG", "name too long"),
        _ => return ("EIO", error.to_string()),
    };
    (known.0, known.1.into())
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;

    /// Node's messages for `fs.readFileSync(path)` and similar calls.
    #[test]
    fn words_file_errors_like_node() {
        let message = |kind: ErrorKind| Error::io(&kind.into(), "open", "/a").message;
        for (kind, expected) in [
            (
                ErrorKind::NotFound,
                "ENOENT: no such file or directory, open '/a'",
            ),
            (
                ErrorKind::PermissionDenied,
                "EACCES: permission denied, open '/a'",
            ),
            (
                ErrorKind::NotADirectory,
                "ENOTDIR: not a directory, open '/a'",
            ),
            (
                ErrorKind::AlreadyExists,
                "EEXIST: file already exists, open '/a'",
            ),
        ] {
            assert_eq!(message(kind), expected);
        }
        let read = Error::io(&ErrorKind::IsADirectory.into(), "read", "");
        assert_eq!(
            read.message,
            "EISDIR: illegal operation on a directory, read"
        );
        assert_eq!(read.code, Some("EISDIR"));
    }
}
