//! Opaque labels assigned by the archive owner. Never infer a remote or path.
use std::io;

pub(super) struct SourceId(String);

impl SourceId {
    pub fn parse(value: String) -> io::Result<Self> {
        if value.len() != 36
            || value == "00000000-0000-0000-0000-000000000000"
            || !value.bytes().enumerate().all(|(i, byte)| match i {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
            })
        {
            return Err(io::Error::other("expected a nonzero lowercase source UUID"));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::SourceId;

    #[test]
    fn requires_a_canonical_label_without_echoing_input() {
        assert!(SourceId::parse("dfa54301-a98b-4152-85f8-2e730a92aa5b".into()).is_ok());
        for invalid in [
            "",
            "00000000-0000-0000-0000-000000000000",
            "dfa54301-a98b-4152-85f8-2e730a92aa5B",
            "dfa54301-a98b-4152-85f8-2e730a92aa5-",
            "private/path",
        ] {
            let error = SourceId::parse(invalid.into()).err().unwrap();
            assert_eq!(
                error.to_string(),
                "expected a nonzero lowercase source UUID"
            );
        }
    }
}
