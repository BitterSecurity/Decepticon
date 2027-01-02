//! Versioned checkpoint metadata. Parsing and comparison never access the database or filesystem.
use std::io;

pub(super) const DUMP: &str = "decepticon_quantum.dump";
pub(super) const MANIFEST: &str = "manifest.json";
const FORMAT: u64 = 1;
const REQUIRED: [&str; 5] = [
    "checkpoint_blobs",
    "checkpoint_writes",
    "checkpoints",
    "lgs_thread",
    "store",
];

#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct Snapshot {
    pub(super) format_version: u64,
    pub(super) source_database: String,
    dump_file: String,
    dump_sha256: String,
    pub(super) dump_bytes: u64,
    pub(super) tables: Vec<String>,
    pub(super) content_digest: String,
}

pub(super) fn require_quantum_tables(tables: &[String]) -> io::Result<()> {
    for name in REQUIRED {
        if !tables.iter().any(|table| table == name) {
            return Err(io::Error::other(format!(
                "database is missing Quantum table {name}"
            )));
        }
    }
    Ok(())
}

impl Snapshot {
    pub(super) fn new(
        source_database: String,
        tables: &[String],
        content_digest: &str,
        dump_sha256: String,
        dump_bytes: u64,
    ) -> Self {
        Self {
            format_version: FORMAT,
            source_database,
            dump_file: DUMP.to_owned(),
            dump_sha256,
            dump_bytes,
            tables: tables.to_vec(),
            content_digest: content_digest.to_owned(),
        }
    }

    pub(super) fn encode(&self) -> io::Result<Vec<u8>> {
        self.validate()?;
        Ok(serde_json::to_vec_pretty(self)?)
    }

    pub(super) fn parse(raw: &[u8]) -> io::Result<Self> {
        let snapshot: Snapshot = serde_json::from_slice(raw)
        .map_err(|error| io::Error::other(format!(
            "invalid manifest JSON or field type at line {}, column {}; use an intact version 1 manifest",
            error.line(), error.column()
        )))?;
        snapshot.validate()?;
        Ok(snapshot)
    }

    pub(super) fn verify_dump(&self, digest: &str, bytes: u64) -> io::Result<()> {
        if digest != self.dump_sha256 || bytes != self.dump_bytes {
            return Err(io::Error::other(
                "snapshot dump does not match the manifest",
            ));
        }
        Ok(())
    }

    fn validate(&self) -> io::Result<()> {
        if self.format_version != FORMAT || self.dump_file != DUMP {
            return Err(io::Error::other("unsupported snapshot manifest"));
        }
        if self.source_database.is_empty() || self.dump_bytes == 0 {
            return Err(io::Error::other(
                "manifest requires a source_database and positive dump_bytes; use an intact backup",
            ));
        }
        for (field, digest) in [
            ("content_digest", &self.content_digest),
            ("dump_sha256", &self.dump_sha256),
        ] {
            if digest.len() != 64
                || !digest
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(io::Error::other(format!(
                    "invalid manifest {field}: expected 64 lowercase hexadecimal digits; use an intact backup"
                )));
            }
        }
        let mut names = std::collections::HashSet::new();
        if self
            .tables
            .iter()
            .any(|name| name.is_empty() || !names.insert(name))
        {
            return Err(io::Error::other(
                "manifest tables must contain unique, nonempty names; use an intact backup",
            ));
        }
        require_quantum_tables(&self.tables)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_incomplete_snapshot_metadata() {
        let mut snapshot = Snapshot {
            format_version: FORMAT,
            source_database: "fixture".to_owned(),
            dump_file: DUMP.to_owned(),
            dump_sha256: "a".repeat(64),
            dump_bytes: 42,
            tables: REQUIRED.map(str::to_owned).to_vec(),
            content_digest: "b".repeat(64),
        };
        snapshot.validate().unwrap();
        for invalid in ["unknown".to_owned(), "x".repeat(64), "a".repeat(63)] {
            snapshot.content_digest = invalid;
            assert!(snapshot.validate().is_err());
        }
        snapshot.content_digest = "b".repeat(64);
        snapshot.tables.push("store".to_owned());
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn preserves_v1_fields_and_checks_both_dump_properties() {
        let fixture = serde_json::json!({
            "format_version": 1, "source_database": "fixture", "dump_file": "decepticon_quantum.dump",
            "dump_sha256": "a".repeat(64), "dump_bytes": 42,
            "tables": ["checkpoint_blobs", "checkpoint_writes", "checkpoints", "lgs_thread", "store"],
            "content_digest": "b".repeat(64)
        });
        let bytes = serde_json::to_vec_pretty(&fixture).unwrap();
        let parsed = Snapshot::parse(&bytes).unwrap();
        assert_eq!(parsed.encode().unwrap(), bytes);
        let digest = "a".repeat(64);
        parsed.verify_dump(&digest, 42).unwrap();
        assert!(parsed.verify_dump(&digest, 41).is_err());
        assert!(parsed.verify_dump(&"c".repeat(64), 42).is_err());
    }

    #[test]
    fn invalid_metadata_cannot_be_published_or_echoed() {
        let tables = REQUIRED.map(str::to_owned);
        let snapshot = Snapshot::new("db".into(), &tables, &"b".repeat(64), "a".repeat(64), 0);
        assert!(snapshot.encode().is_err());
        let error = Snapshot::parse(br#"{"format_version":"private-marker"}"#)
            .err()
            .unwrap();
        assert!(!error.to_string().contains("private-marker"));
    }
}
