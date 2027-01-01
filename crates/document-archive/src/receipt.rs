//! Validate the exact acknowledgment independently of the database client.
use std::io;

pub(super) fn verify(
    success: bool,
    response: &[u8],
    revision: &str,
    count: usize,
) -> io::Result<()> {
    if !success {
        return Err(io::Error::other("archive transaction failed"));
    }
    if count == 0 || response != format!("archive-ok:{revision}:{count}\n").as_bytes() {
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
        assert!(verify(true, receipt, "revision", 3).is_ok());
        assert!(verify(false, receipt, "revision", 3).is_err());
        assert!(verify(true, receipt, "other", 3).is_err());
        assert!(verify(true, receipt, "revision", 2).is_err());
        assert!(verify(true, b"archive-ok:revision:0\n", "revision", 0).is_err());
        assert!(verify(true, &receipt.repeat(2), "revision", 3).is_err());
    }

    #[test]
    fn malformed_responses_do_not_leak_data() {
        for response in [
            b"".as_slice(),
            b"private-detail",
            b"\xff",
            b"archive-ok:revision:3",
        ] {
            let err = verify(true, response, "revision", 3).unwrap_err();
            assert_eq!(err.to_string(), "archive result unconfirmed");
        }
    }
}
