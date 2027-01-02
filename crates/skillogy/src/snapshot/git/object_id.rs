//! Validate Git's single-line object identifiers without retaining diagnostics.
use std::io;

fn invalid() -> io::Error {
    io::Error::other("invalid object id")
}

pub(super) fn parse(record: &[u8], width: usize) -> io::Result<&str> {
    let id = record.strip_suffix(b"\n").ok_or_else(invalid)?;
    if id.len() != width || !id.iter().all(u8::is_ascii_hexdigit) {
        return Err(invalid());
    }
    str::from_utf8(id).map_err(|_| invalid())
}

pub(super) fn revision(response: &[u8]) -> io::Result<&str> {
    if let Some(record) = response.strip_prefix(b"sha1\n") {
        parse(record, 40)
    } else if let Some(record) = response.strip_prefix(b"sha256\n") {
        parse(record, 64)
    } else {
        Err(invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_one_complete_record_of_the_declared_width() {
        for (format, width, other) in [("sha1", 40, 64), ("sha256", 64, 40)] {
            let id = "a".repeat(width);
            let line = format!("{format}\n{id}\n");
            assert_eq!(revision(line.as_bytes()).unwrap(), id);
            for malformed in [
                format!("{format}\n{id}"),
                format!("{format}\n {id}\n"),
                format!("{line}\n"),
                format!("{line}{id}\n"),
                format!("{format}\n{}\n", "b".repeat(other)),
                format!("{format}\n{}\n", "z".repeat(width)),
                format!("unknown\n{id}\n"),
            ] {
                assert!(revision(malformed.as_bytes()).is_err());
            }
        }
    }

    #[test]
    fn never_reports_invalid_bytes() {
        let err = revision(b"sha1\nprivate-marker\xff\n").unwrap_err();
        assert_eq!(err.to_string(), "invalid object id");
        assert!(!format!("{err:?}").contains("private-marker"));
    }
}
