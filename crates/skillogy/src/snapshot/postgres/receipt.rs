//! Validate the exact acknowledgment independently of the database client.
use std::io;

pub(super) fn verify(
    success: bool,
    response: &[u8],
    revision: &str,
    count: usize,
    source_id: Option<&str>,
    copy_id: Option<&str>,
) -> io::Result<()> {
    if !success {
        return Err(io::Error::other("archive transaction failed"));
    }
    let suffix = match (source_id, copy_id) {
        (Some(source), Some(copy)) => format!(":{source}:copy:{copy}"),
        (Some(source), None) => format!(":{source}"),
        (None, None) => String::new(),
        (None, Some(_)) => return Err(io::Error::other("missing source ID")),
    };
    if count == 0 || response != format!("archive-ok:{revision}:{count}{suffix}\n").as_bytes() {
        return Err(io::Error::other("archive result unconfirmed"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::verify;

    #[test]
    fn only_a_single_matching_receipt_confirms_success() {
        let receipt = b"archive-ok:revision:3\n";
        assert!(verify(true, receipt, "revision", 3, None, None).is_ok());
        assert!(verify(false, receipt, "revision", 3, None, None).is_err());
        assert!(verify(true, receipt, "other", 3, None, None).is_err());
        assert!(verify(true, receipt, "revision", 2, None, None).is_err());
        assert!(verify(true, b"archive-ok:revision:0\n", "revision", 0, None, None).is_err());
        assert!(verify(true, &receipt.repeat(2), "revision", 3, None, None).is_err());
    }

    #[test]
    fn source_checks_require_a_matching_receipt() {
        let receipt = b"archive-ok:revision:3:first\n";
        assert!(verify(true, receipt, "revision", 3, Some("first"), None).is_ok());
        assert!(verify(true, receipt, "revision", 3, Some("other"), None).is_err());
        assert!(verify(true, receipt, "revision", 3, None, None).is_err());
        assert!(
            verify(
                true,
                b"archive-ok:revision:3\n",
                "revision",
                3,
                Some("first"),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn copy_receipt_binds_both_identities() {
        let check = |response: &[u8]| verify(true, response, "rev", 1, Some("a"), Some("b"));
        assert!(check(b"archive-ok:rev:1:a:copy:b\n").is_ok());
        assert!(check(b"archive-ok:rev:1:a\n").is_err());
        assert!(check(b"archive-ok:rev:1:a:copy:c\n").is_err());
        assert!(check(b"archive-ok:rev:1:b:copy:a\n").is_err());
    }

    #[test]
    fn malformed_responses_do_not_leak_data() {
        for response in [
            b"".as_slice(),
            b"private-detail",
            b"\xff",
            b"archive-ok:revision:3",
        ] {
            let err = verify(true, response, "revision", 3, None, None).unwrap_err();
            assert_eq!(err.to_string(), "archive result unconfirmed");
        }
    }
}
