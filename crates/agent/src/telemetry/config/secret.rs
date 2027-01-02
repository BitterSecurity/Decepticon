use super::local_files::LocalFiles;
use std::io::{Read, Write};
use uuid::Uuid;

#[derive(Clone)]
pub struct FindingKeySecret([u8; 32]);

impl std::fmt::Debug for FindingKeySecret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("FindingKeySecret([redacted])")
    }
}

impl FindingKeySecret {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

pub(super) fn load(directory: &LocalFiles) -> Option<FindingKeySecret> {
    if let Ok(mut file) = directory.create_new("finding_key_secret") {
        let mut bytes = [0_u8; 32];
        bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        let secret = FindingKeySecret::from_bytes(bytes);
        let encoded = secret
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        file.write_all(encoded.as_bytes()).ok()?;
        file.sync_all().ok()?;
    }
    let file = directory.open_regular("finding_key_secret")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata().ok()?.permissions().mode() & 0o077 != 0 {
            return None;
        }
    }
    // The writers emit 64 digits. Allow surrounding whitespace and CRLF.
    const LIMIT: u64 = 128;
    let mut raw = String::new();
    file.take(LIMIT + 1).read_to_string(&mut raw).ok()?;
    if raw.len() as u64 > LIMIT {
        return None;
    }
    parse(&raw)
}

fn parse(raw: &str) -> Option<FindingKeySecret> {
    let encoded = raw.trim_ascii();
    if encoded.len() != 64 || !encoded.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0_u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&encoded[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(FindingKeySecret(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn accepts_only_hex_pairs_with_ascii_padding() {
        let valid = format!(" {}\r\n", "aB".repeat(32));
        assert_eq!(parse(&valid).unwrap().as_bytes(), &[0xab; 32]);
        for invalid in [
            format!("界{}", "0".repeat(61)),
            "+1".repeat(32),
            "0".repeat(63),
            "ff".repeat(33),
        ] {
            assert!(parse(&invalid).is_none());
        }
    }

    #[test]
    fn preserves_existing_invalid_files() {
        let root = tempfile::tempdir().unwrap();
        let files = LocalFiles::open(root.path(), true).unwrap().unwrap();
        let path = root.path().join("telemetry/finding_key_secret");
        assert!(load(&files).is_some());
        for invalid in [
            vec![0xff; 64],
            format!("{}{}", " ".repeat(65), "0".repeat(64)).into_bytes(),
        ] {
            fs::write(&path, &invalid).unwrap();
            assert!(load(&files).is_none());
            assert_eq!(fs::read(&path).unwrap(), invalid);
        }
    }
}
